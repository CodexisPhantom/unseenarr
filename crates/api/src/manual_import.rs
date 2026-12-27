//! Importing files by hand from a server folder and matching failed TV
//! imports. Both paths reuse the download importer for placement, sidecars,
//! quality recording and overwrite rules.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path as FsPath, PathBuf};

use axum::Json;
use axum::extract::{Path, State};
use db::entities::{downloads, quality_profiles};
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::backfill::file_quality;
use unseenarr_core::library::{is_extras_folder, is_movie_video};
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::{Item, Profile};
use unseenarr_core::quality::Quality;
use unseenarr_core::scoring::{self, Existing};
use unseenarr_core::tv_release;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, ImportRun, Require};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;
use crate::importer::{self, Plan, TvManualMapping};

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "manual import");
    Problem::internal()
}

fn default_media_kind() -> String {
    "movie".to_owned()
}

fn clean_absolute(raw: &str) -> Result<PathBuf, Problem> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(Problem::validation("path", "must not be empty"));
    }
    let path = FsPath::new(raw);
    if !path.is_absolute() {
        return Err(Problem::validation("path", "must be an absolute path"));
    }
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(Problem::validation("path", "must not contain `..`"));
    }
    Ok(path.components().collect())
}

fn safe_relative(raw: &str) -> Result<PathBuf, Problem> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(Problem::validation("path", "must not be empty"));
    }
    let path = FsPath::new(raw);
    if path.is_absolute() {
        return Err(Problem::validation(
            "path",
            "must be relative to the folder",
        ));
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => {
                return Err(Problem::validation(
                    "path",
                    "must stay inside the folder, without `..`",
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(Problem::validation("path", "must name a file"));
    }
    Ok(clean)
}

/// The server folders a manual import may read: the caller's root folders
/// and, for a caller with `import:run` in every library, every download
/// client's configured local path, canonicalized.
async fn allowed_roots(state: &AppState, caller: &Caller) -> Result<Vec<PathBuf>, Problem> {
    let mut candidates = Vec::new();
    for folder in db::root_folders::list(&state.db).await.map_err(failed)? {
        if !caller.allows_in_library(Permission::ImportRun, folder.library_id) {
            continue;
        }
        candidates.push(folder.path);
    }
    // Download clients are shared by every library, so a caller scoped to
    // some libraries cannot use their paths to read another library's
    // downloads.
    if caller.has_all_libraries(Permission::ImportRun) {
        for client in db::download_clients::list(&state.db)
            .await
            .map_err(failed)?
        {
            let Some(local) = client
                .model
                .local_path
                .as_deref()
                .map(str::trim)
                .filter(|path| !path.is_empty())
            else {
                continue;
            };
            candidates.push(local.to_owned());
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut roots = Vec::new();
        for candidate in candidates {
            if let Ok(canonical) = std::fs::canonicalize(&candidate)
                && canonical.is_dir()
            {
                roots.push(canonical);
            }
        }
        roots
    })
    .await
    .map_err(failed)
}

fn inside_any(path: &FsPath, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .any(|root| path == root.as_path() || path.starts_with(root))
}

/// Resolves a server folder after canonicalizing it, refusing paths outside
/// the allowed folders. Symlinks and `..` are checked on the resolved path.
async fn resolve_folder(state: &AppState, caller: &Caller, raw: &str) -> Result<PathBuf, Problem> {
    let path = clean_absolute(raw)?;
    let roots = allowed_roots(state, caller).await?;
    tokio::task::spawn_blocking(move || {
        let canonical = std::fs::canonicalize(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Problem::validation("path", "does not exist"),
            _ => Problem::validation("path", "cannot be read"),
        })?;
        let metadata = std::fs::metadata(&canonical)
            .map_err(|_| Problem::validation("path", "cannot be read"))?;
        if !metadata.is_dir() {
            return Err(Problem::validation("path", "is not a directory"));
        }
        if !inside_any(&canonical, &roots) {
            return Err(Problem::validation(
                "path",
                "must be inside a root folder or a download client's local path",
            ));
        }
        Ok(canonical)
    })
    .await
    .map_err(failed)?
}

fn relative_slash(folder: &FsPath, file: &FsPath) -> String {
    let relative = file.strip_prefix(folder).unwrap_or(file);
    relative
        .components()
        .filter_map(|part| match part {
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn parsed_quality(kind: &str, relative: &str, file_name: &str) -> Quality {
    if kind == db::profiles::SHOW {
        tv_release::parse(file_name).quality
    } else {
        file_quality(relative, "")
    }
}

/// One video file in an allowed server folder.
#[derive(Clone, Debug)]
struct FoundFile {
    relative: String,
    name: String,
    size: i64,
}

/// Reads the video files of a folder on the server. Paths are canonicalized
/// and must stay inside the canonical folder.
async fn scan_folder(folder: PathBuf) -> Result<Vec<FoundFile>, Problem> {
    tokio::task::spawn_blocking(move || {
        let videos = match importer::find_source_videos(&folder) {
            Ok(videos) => videos,
            Err(importer::ImportError::NoVideo(_)) => return Ok(Vec::new()),
            Err(importer::ImportError::NotFound(message)) => {
                return Err(Problem::validation("path", &message));
            }
            Err(error) => {
                return Err(Problem::validation(
                    "path",
                    &format!("cannot be read: {error}"),
                ));
            }
        };
        let mut found = Vec::with_capacity(videos.len());
        for video in videos {
            let canonical = std::fs::canonicalize(&video)
                .map_err(|_| Problem::validation("path", "cannot be read"))?;
            if !canonical.starts_with(&folder) {
                return Err(Problem::validation(
                    "path",
                    "a video file resolves outside the folder",
                ));
            }
            let metadata = std::fs::metadata(&canonical)
                .map_err(|_| Problem::validation("path", "cannot be read"))?;
            if !metadata.is_file() {
                continue;
            }
            let name = canonical
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            found.push(FoundFile {
                relative: relative_slash(&folder, &canonical),
                name,
                size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            });
        }
        found.sort_by(|a, b| a.relative.cmp(&b.relative));
        Ok(found)
    })
    .await
    .map_err(failed)?
}

/// Resolves one relative file path from an allowed folder and checks that it
/// is a video file the scan would list.
fn resolve_relative_file(folder: &FsPath, relative: &str) -> Result<(String, PathBuf), Problem> {
    let relative_path = safe_relative(relative)?;
    let joined = folder.join(&relative_path);
    let canonical = std::fs::canonicalize(&joined).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Problem::validation("path", "does not exist"),
        _ => Problem::validation("path", "cannot be read"),
    })?;
    if !canonical.starts_with(folder) {
        return Err(Problem::validation(
            "path",
            "resolves outside the import folder",
        ));
    }
    let metadata =
        std::fs::metadata(&canonical).map_err(|_| Problem::validation("path", "cannot be read"))?;
    if !metadata.is_file() {
        return Err(Problem::validation("path", "is not a file"));
    }
    let name = canonical
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !is_movie_video(&name) || importer::is_sample(&name) {
        return Err(Problem::validation(
            "path",
            "is not an importable video file",
        ));
    }
    let normalized = relative_slash(folder, &canonical);
    let mut parts: Vec<&str> = normalized.split('/').collect();
    parts.pop();
    if parts.iter().any(|part| is_extras_folder(part)) {
        return Err(Problem::validation(
            "path",
            "is inside an extras folder and is not imported",
        ));
    }
    Ok((normalized, canonical))
}

/// Request to list the importable video files of a server folder.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualScanRequest {
    /// Absolute path of a folder on the server, inside a root folder or a
    /// download client's local path.
    pub path: String,
    /// `movie` or `show`; chooses the quality parser. Defaults to `movie`.
    #[serde(default = "default_media_kind")]
    pub media_kind: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualScanFile {
    /// Relative to the scanned folder, with `/` between the parts.
    pub path: String,
    pub name: String,
    pub size: i64,
    pub quality_id: i32,
    pub quality_name: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualScanResult {
    /// The canonical folder on the server.
    pub path: String,
    pub files: Vec<ManualScanFile>,
}

/// Lists the video files of a folder the server can read. Paths outside the
/// allowed folders are refused.
#[utoipa::path(
    post,
    path = "/api/v1/import/manual/scan",
    tag = "import",
    request_body = ManualScanRequest,
    responses(
        (status = 200, description = "The video files in the folder", body = ManualScanResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "The path is not an allowed readable folder", body = Problem),
    )
)]
pub async fn scan_manual(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    Json(body): Json<ManualScanRequest>,
) -> Result<Json<ManualScanResult>, Problem> {
    if !matches!(
        body.media_kind.as_str(),
        db::profiles::MOVIE | db::profiles::SHOW
    ) {
        return Err(Problem::validation(
            "mediaKind",
            "must be `movie` or `show`",
        ));
    }
    let folder = resolve_folder(&state, &caller, &body.path).await?;
    let found = scan_folder(folder.clone()).await?;
    let files = found
        .into_iter()
        .map(|file| {
            let quality = parsed_quality(&body.media_kind, &file.relative, &file.name);
            ManualScanFile {
                path: file.relative,
                name: file.name,
                size: file.size,
                quality_id: quality.id(),
                quality_name: quality.name().to_owned(),
            }
        })
        .collect();
    Ok(Json(ManualScanResult {
        path: folder.to_string_lossy().into_owned(),
        files,
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualImportFile {
    /// Video file path relative to the folder named by the request.
    pub path: String,
    /// `movie` or `show`.
    pub target_kind: String,
    #[serde(default)]
    pub movie_id: Option<i32>,
    #[serde(default)]
    pub show_id: Option<i32>,
    /// Movie or show profile attachment id. Defaults to the primary profile.
    #[serde(default)]
    pub profile_id: Option<i32>,
    /// Episodes a show file covers.
    #[serde(default)]
    pub episode_ids: Vec<i32>,
    /// Quality override; parsed from the file name when omitted.
    #[serde(default)]
    pub quality_id: Option<i32>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualImportRequest {
    /// Absolute path of a folder on the server, inside a root folder or a
    /// download client's local path.
    pub path: String,
    pub files: Vec<ManualImportFile>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualImported {
    pub path: String,
    pub target_kind: String,
    pub target_id: i32,
    pub file_ids: Vec<i32>,
    pub targets: Vec<String>,
    pub already: bool,
    pub is_upgrade: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualImportFailure {
    pub path: String,
    pub code: String,
    pub message: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManualImportResult {
    pub imported: Vec<ManualImported>,
    pub failed: Vec<ManualImportFailure>,
}

enum PreparedTarget {
    Movie {
        movie_id: i32,
        library_id: i32,
        profile_id: i32,
        quality_id: i32,
    },
    Show {
        show_id: i32,
        library_id: i32,
        profile_id: i32,
        quality_id: i32,
        episode_ids: Vec<i32>,
    },
}

struct PreparedImport {
    relative: String,
    source: PathBuf,
    identity: importer::SourceIdentity,
    size: i64,
    release_title: String,
    incoming_version: u8,
    target: PreparedTarget,
}

fn core_profile(model: &quality_profiles::Model) -> Result<(Profile, bool), Problem> {
    let items: Vec<Item> = serde_json::from_value(model.items.clone()).map_err(failed)?;
    Ok((
        Profile {
            name: model.name.clone(),
            items,
            cutoff_quality_id: model.cutoff_quality_id,
            language: model.language.clone(),
            min_format_score: model.min_format_score,
            cutoff_format_score: model.cutoff_format_score,
            min_upgrade_format_score: model.min_upgrade_format_score,
        },
        model.upgrade_allowed,
    ))
}

fn profile_allows(profile: &Profile, quality: Quality) -> bool {
    profile.items.iter().any(|item| match item {
        Item::Quality {
            quality_id,
            allowed,
        } => *quality_id == quality.id() && *allowed,
        Item::Group {
            quality_ids,
            allowed,
            ..
        } => *allowed && quality_ids.contains(&quality.id()),
    })
}

fn movie_quality_check(
    profile: &Profile,
    upgrade_allowed: bool,
    existing: &db::entities::movie_files::Model,
    incoming: Quality,
    incoming_version: u8,
) -> Result<(), Problem> {
    let existing_quality = Quality::from_id(existing.quality_id).unwrap_or(Quality::Unknown);
    if incoming == Quality::Unknown {
        if existing_quality == Quality::Unknown {
            return Ok(());
        }
        return Err(Problem::validation(
            "qualityId",
            &format!(
                "cannot replace the existing movie file quality `{}` with Unknown",
                existing_quality.name()
            ),
        ));
    }
    if existing_quality == Quality::Unknown {
        return Ok(());
    }
    match incoming.cmp(&existing_quality) {
        std::cmp::Ordering::Less => Err(Problem::validation(
            "qualityId",
            &format!(
                "`{}` is lower than the existing file quality `{}`",
                incoming.name(),
                existing_quality.name()
            ),
        )),
        std::cmp::Ordering::Equal => Ok(()),
        std::cmp::Ordering::Greater => {
            let existing_name = existing
                .scene_name
                .as_deref()
                .unwrap_or(&existing.relative_path);
            let existing_version = unseenarr_core::release::parse(existing_name).version;
            let existing = Existing {
                quality: existing_quality,
                version: existing_version,
                custom_format_score: 0,
                indexer_flags_known: false,
            };
            if scoring::release_upgrades_file(
                profile,
                upgrade_allowed,
                existing,
                incoming,
                0,
                incoming_version,
            ) {
                Ok(())
            } else {
                Err(Problem::validation(
                    "qualityId",
                    "does not upgrade the existing movie file",
                ))
            }
        }
    }
}

fn show_quality_check(
    profile: &Profile,
    upgrade_allowed: bool,
    existing: &db::entities::episode_files::Model,
    incoming: Quality,
    incoming_version: u8,
) -> Result<(), Problem> {
    let existing_quality = Quality::from_id(existing.quality_id).unwrap_or(Quality::Unknown);
    if incoming == Quality::Unknown {
        if existing_quality == Quality::Unknown {
            return Ok(());
        }
        return Err(Problem::validation(
            "qualityId",
            &format!(
                "cannot replace the existing episode file quality `{}` with Unknown",
                existing_quality.name()
            ),
        ));
    }
    if existing_quality == Quality::Unknown {
        return Ok(());
    }
    match incoming.cmp(&existing_quality) {
        std::cmp::Ordering::Less => Err(Problem::validation(
            "qualityId",
            &format!(
                "`{}` is lower than the existing file quality `{}`",
                incoming.name(),
                existing_quality.name()
            ),
        )),
        std::cmp::Ordering::Equal => Ok(()),
        std::cmp::Ordering::Greater => {
            let existing_name = existing
                .scene_name
                .as_deref()
                .unwrap_or(&existing.relative_path);
            let existing_version = tv_release::parse(existing_name).version;
            let existing = Existing {
                quality: existing_quality,
                version: existing_version,
                custom_format_score: 0,
                indexer_flags_known: false,
            };
            if scoring::release_upgrades_file(
                profile,
                upgrade_allowed,
                existing,
                incoming,
                0,
                incoming_version,
            ) {
                Ok(())
            } else {
                Err(Problem::validation(
                    "qualityId",
                    "does not upgrade the existing episode file",
                ))
            }
        }
    }
}

enum QualityTarget<'a> {
    Movie(&'a db::movies::Movie),
    Show(i32),
}

/// Checks the incoming quality against the target profile and the files the
/// profile already has, as a normal grab or import does.
async fn prepare_quality_check(
    state: &AppState,
    link_id: i32,
    target: QualityTarget<'_>,
    episode_ids: &[i32],
    quality: Quality,
    incoming_version: u8,
) -> Result<(), Problem> {
    let quality_profile_id = match &target {
        QualityTarget::Movie(movie) => movie
            .profiles
            .iter()
            .find(|link| link.id == link_id)
            .map(|link| link.quality_profile_id),
        QualityTarget::Show(show_id) => db::shows::profiles_of(&state.db, *show_id)
            .await
            .map_err(failed)?
            .into_iter()
            .find(|link| link.id == link_id)
            .map(|link| link.quality_profile_id),
    }
    .ok_or_else(|| Problem::validation("profileId", "must be a profile of the target title"))?;
    let model = db::profiles::find(&state.db, quality_profile_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the quality profile does not exist"))?;
    let (profile, upgrade_allowed) = core_profile(&model)?;
    if !profile_allows(&profile, quality) {
        return Err(Problem::validation(
            "qualityId",
            &format!("`{}` is not allowed by the quality profile", quality.name()),
        ));
    }
    match target {
        QualityTarget::Movie(movie) => {
            let Some(link) = movie.profiles.iter().find(|link| link.id == link_id) else {
                return Ok(());
            };
            let Some(file_id) = link.file_id else {
                return Ok(());
            };
            if let Some(existing) = db::movies::find_file(&state.db, movie.model.id, file_id)
                .await
                .map_err(failed)?
            {
                movie_quality_check(
                    &profile,
                    upgrade_allowed,
                    &existing,
                    quality,
                    incoming_version,
                )?;
            }
        }
        QualityTarget::Show(show_id) => {
            let mut checked = HashSet::new();
            for episode_id in episode_ids {
                let files = db::shows::files_of_episode(&state.db, *episode_id)
                    .await
                    .map_err(failed)?;
                for existing in files {
                    if existing.show_id != show_id
                        || existing.show_profile_id != Some(link_id)
                        || !checked.insert(existing.id)
                    {
                        continue;
                    }
                    show_quality_check(
                        &profile,
                        upgrade_allowed,
                        &existing,
                        quality,
                        incoming_version,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Checks a failed show match's download quality against the chosen show
/// profile and the episode files it would replace.
pub(crate) async fn queue_quality_check(
    state: &AppState,
    show_id: i32,
    link_id: i32,
    episode_ids: &[i32],
    quality_id: i32,
    release_title: &str,
) -> Result<(), Problem> {
    let quality = Quality::from_id(quality_id).unwrap_or(Quality::Unknown);
    let version = tv_release::parse(release_title).version;
    prepare_quality_check(
        state,
        link_id,
        QualityTarget::Show(show_id),
        episode_ids,
        quality,
        version,
    )
    .await
}

/// Rechecks the target against the current rows while the caller holds the
/// title lock, before the import places or replaces anything.
async fn recheck_prepared_quality(
    state: &AppState,
    item: &PreparedImport,
) -> Result<(), Problem> {
    match &item.target {
        PreparedTarget::Movie {
            movie_id,
            profile_id,
            quality_id,
            ..
        } => {
            let quality =
                Quality::from_id(*quality_id).unwrap_or(Quality::Unknown);
            let movie = db::movies::find(&state.db, *movie_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?;
            prepare_quality_check(
                state,
                *profile_id,
                QualityTarget::Movie(&movie),
                &[],
                quality,
                item.incoming_version,
            )
            .await
        }
        PreparedTarget::Show {
            show_id,
            profile_id,
            quality_id,
            episode_ids,
            ..
        } => {
            let quality =
                Quality::from_id(*quality_id).unwrap_or(Quality::Unknown);
            if db::shows::find(&state.db, *show_id)
                .await
                .map_err(failed)?
                .is_none()
            {
                return Err(Problem::not_found());
            }
            prepare_quality_check(
                state,
                *profile_id,
                QualityTarget::Show(*show_id),
                episode_ids,
                quality,
                item.incoming_version,
            )
            .await
        }
    }
}

fn ensure_no_symlink_below(folder: &FsPath, relative: &FsPath) -> Result<(), Problem> {
    let mut current = folder.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(Problem::validation(
                    "path",
                    "must not pass through a symbolic link",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Problem::validation("path", "does not exist"));
            }
            Err(_) => return Err(Problem::validation("path", "cannot be read")),
        }
    }
    Ok(())
}

/// Checks the source again under the title lock before the importer runs.
async fn revalidate_source(folder: &FsPath, item: &PreparedImport) -> Result<(), Problem> {
    let folder = folder.to_path_buf();
    let relative = item.relative.clone();
    let source = item.source.clone();
    let identity = item.identity.clone();
    tokio::task::spawn_blocking(move || -> Result<(), Problem> {
        let canonical_folder = std::fs::canonicalize(&folder)
            .map_err(|_| Problem::validation("path", "cannot be read"))?;
        if !source.starts_with(&canonical_folder) {
            return Err(Problem::validation(
                "path",
                "resolves outside the import folder",
            ));
        }
        let joined = canonical_folder.join(&relative);
        match std::fs::canonicalize(&joined) {
            Ok(canonical) if canonical == source => {}
            Ok(_) => {
                return Err(Problem::validation(
                    "path",
                    "changed during the import",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Problem::validation("path", "does not exist"));
            }
            Err(_) => return Err(Problem::validation("path", "cannot be read")),
        }
        identity
            .verify(&source)
            .map_err(|error| Problem::validation("path", &error.to_string()))
    })
    .await
    .map_err(failed)?
}

async fn prepare_file(
    state: &AppState,
    caller: &Caller,
    folder: &FsPath,
    file: &ManualImportFile,
    assigned_episodes: &mut HashMap<(i32, i32), String>,
) -> Result<PreparedImport, Problem> {
    let raw = file.path.clone();
    let requested = safe_relative(&raw)?;
    let folder_for_read = folder.to_path_buf();
    let (relative, source, size, identity) = tokio::task::spawn_blocking(
        move || -> Result<(String, PathBuf, i64, importer::SourceIdentity), Problem> {
            ensure_no_symlink_below(&folder_for_read, &requested)?;
            let (relative, source) = resolve_relative_file(&folder_for_read, &raw)?;
            let metadata = std::fs::symlink_metadata(&source)
                .map_err(|_| Problem::validation("path", "cannot be read"))?;
            if metadata.file_type().is_symlink() {
                return Err(Problem::validation("path", "is a symbolic link"));
            }
            if !metadata.is_file() {
                return Err(Problem::validation("path", "is not a file"));
            }
            let size = i64::try_from(metadata.len()).unwrap_or(i64::MAX);
            let identity = importer::SourceIdentity::capture(&source)
                .map_err(|error| Problem::validation("path", &error.to_string()))?;
            Ok((relative, source, size, identity))
        },
    )
    .await
    .map_err(failed)??;
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if file.target_kind != db::profiles::MOVIE && file.target_kind != db::profiles::SHOW {
        return Err(Problem::validation(
            "targetKind",
            "must be `movie` or `show`",
        ));
    }
    let quality = match file.quality_id {
        Some(id) => Quality::from_id(id)
            .ok_or_else(|| Problem::validation("qualityId", "must be a quality id"))?,
        None => parsed_quality(&file.target_kind, &relative, &name),
    };
    if file.target_kind == db::profiles::SHOW && !quality.is_tv() {
        return Err(Problem::validation(
            "qualityId",
            "must be a TV quality for a show file",
        ));
    }
    let incoming_version = if file.target_kind == db::profiles::SHOW {
        tv_release::parse(&name).version
    } else {
        unseenarr_core::release::parse(&name).version
    };
    if file.target_kind == db::profiles::MOVIE {
        if file.show_id.is_some() || !file.episode_ids.is_empty() {
            return Err(Problem::validation(
                "targetKind",
                "a movie file takes no showId or episodeIds",
            ));
        }
        let movie_id = file
            .movie_id
            .ok_or_else(|| Problem::validation("movieId", "is required for a movie file"))?;
        let movie = db::movies::find(&state.db, movie_id)
            .await
            .map_err(failed)?
            .ok_or_else(Problem::not_found)?;
        let library_id = crate::access::ensure_root_folder_access(
            state,
            caller,
            Permission::ImportRun,
            movie.model.root_folder_id,
        )
        .await?;
        let link = match file.profile_id {
            Some(id) => movie
                .profiles
                .iter()
                .find(|profile| profile.id == id)
                .ok_or_else(|| {
                    Problem::validation("profileId", "must be a profile of this movie")
                })?,
            None => movie
                .profiles
                .iter()
                .find(|profile| profile.is_primary)
                .or_else(|| movie.profiles.first())
                .ok_or_else(|| {
                    Problem::conflict("no_profile", "The movie has no quality profile")
                })?,
        };
        prepare_quality_check(
            state,
            link.id,
            QualityTarget::Movie(&movie),
            &[],
            quality,
            incoming_version,
        )
        .await?;
        Ok(PreparedImport {
            relative,
            source,
            identity,
            size,
            release_title: name,
            incoming_version,
            target: PreparedTarget::Movie {
                movie_id,
                library_id,
                profile_id: link.id,
                quality_id: quality.id(),
            },
        })
    } else {
        if file.movie_id.is_some() {
            return Err(Problem::validation(
                "targetKind",
                "a show file takes no movieId",
            ));
        }
        let show_id = file
            .show_id
            .ok_or_else(|| Problem::validation("showId", "is required for a show file"))?;
        let show = db::shows::find(&state.db, show_id)
            .await
            .map_err(failed)?
            .ok_or_else(Problem::not_found)?;
        let library_id = crate::access::ensure_root_folder_access(
            state,
            caller,
            Permission::ImportRun,
            show.root_folder_id,
        )
        .await?;
        let links = db::shows::profiles_of(&state.db, show_id)
            .await
            .map_err(failed)?;
        let link = match file.profile_id {
            Some(id) => links
                .into_iter()
                .find(|profile| profile.id == id)
                .ok_or_else(|| {
                    Problem::validation("profileId", "must be a profile of this show")
                })?,
            None => links.into_iter().next().ok_or_else(|| {
                Problem::conflict("no_profile", "The show has no quality profile")
            })?,
        };
        let mut episode_ids = Vec::new();
        for id in &file.episode_ids {
            if !episode_ids.contains(id) {
                episode_ids.push(*id);
            }
        }
        if episode_ids.is_empty() {
            return Err(Problem::validation(
                "episodeIds",
                "must list at least one episode for a show file",
            ));
        }
        let episodes = db::shows::episodes_by_ids(&state.db, &episode_ids)
            .await
            .map_err(failed)?;
        if episodes.len() != episode_ids.len()
            || episodes.iter().any(|episode| episode.show_id != show_id)
        {
            return Err(Problem::validation(
                "episodeIds",
                "must be episodes of the show",
            ));
        }
        for id in &episode_ids {
            if let Some(other) = assigned_episodes.insert((show_id, *id), file.path.clone()) {
                return Err(Problem::validation(
                    "episodeIds",
                    &format!(
                        "episode {id} is assigned to more than one file ({other} and {})",
                        file.path
                    ),
                ));
            }
        }
        prepare_quality_check(
            state,
            link.id,
            QualityTarget::Show(show_id),
            &episode_ids,
            quality,
            incoming_version,
        )
        .await?;
        Ok(PreparedImport {
            relative,
            source,
            identity,
            size,
            release_title: name,
            incoming_version,
            target: PreparedTarget::Show {
                show_id,
                library_id,
                profile_id: link.id,
                quality_id: quality.id(),
                episode_ids,
            },
        })
    }
}

fn synthetic_download(
    movie_id: Option<i32>,
    show_id: Option<i32>,
    profile_id: i32,
    quality_id: i32,
    release_title: &str,
    source: &FsPath,
    size: i64,
) -> downloads::Model {
    downloads::Model {
        id: 0,
        movie_id,
        show_id,
        movie_profile_id: movie_id.map(|_| profile_id),
        show_profile_id: show_id.map(|_| profile_id),
        indexer_id: None,
        download_client_id: None,
        client_download_id: String::new(),
        release_title: release_title.to_owned(),
        indexer_flags: None,
        quality_id,
        custom_format_score: 0,
        size,
        state: "importing".to_owned(),
        error: None,
        attempts: 0,
        grabbed_at: db::now(),
        completed_at: None,
        imported_at: None,
        client_item_added: false,
        content_path: Some(source.to_string_lossy().into_owned()),
        tracked_progress: 0.0,
        last_progress_at: None,
        missing_polls: 0,
        import_plan: None,
    }
}

/// Imports the mapped files from a server folder into the library. The source
/// files stay where they are. Placement, sidecars, quality recording and
/// overwrite rules are the download importer's.
#[utoipa::path(
    post,
    path = "/api/v1/import/manual",
    tag = "import",
    request_body = ManualImportRequest,
    responses(
        (status = 200, description = "What was imported and what failed", body = ManualImportResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "A movie or show was not found, or is outside the caller's libraries", body = Problem),
        (status = 409, description = "The target title has no quality profile", body = Problem),
        (status = 422, description = "The path or mapping is not valid, or the quality is not allowed", body = Problem),
    )
)]
pub async fn import_manual(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<ManualImportRequest>,
) -> Result<Json<ManualImportResult>, Problem> {
    if body.files.is_empty() {
        return Err(Problem::validation(
            "files",
            "must list at least one file to import",
        ));
    }
    let folder = resolve_folder(&state, &caller, &body.path).await?;
    let mut seen_paths = HashSet::new();
    let mut assigned_episodes = HashMap::new();
    let mut prepared = Vec::new();
    for file in &body.files {
        let item = prepare_file(&state, &caller, &folder, file, &mut assigned_episodes).await?;
        if !seen_paths.insert(item.source.clone()) {
            return Err(Problem::validation(
                "files",
                "lists the same file more than once",
            ));
        }
        prepared.push(item);
    }
    let mut movie_profiles = HashSet::new();
    for item in &prepared {
        if let PreparedTarget::Movie {
            movie_id,
            profile_id,
            ..
        } = &item.target
            && !movie_profiles.insert((*movie_id, *profile_id))
        {
            return Err(Problem::validation(
                "files",
                "must not list two files for the same movie and quality profile",
            ));
        }
    }

    let plan = Plan::load(&state).await;
    let context = plan.context(&state).ok_or_else(|| {
        Problem::conflict(
            "naming_unavailable",
            "The naming settings could not be read",
        )
    })?;
    let mut imported = Vec::new();
    let mut failures = Vec::new();
    for item in prepared {
        let title_key = match &item.target {
            PreparedTarget::Movie { movie_id, .. } => crate::grab::movie_title_lock_key(*movie_id),
            PreparedTarget::Show { show_id, .. } => crate::grab::show_title_lock_key(*show_id),
        };
        let _title_guard = state.grabs.acquire(&title_key).await;
        if let Err(problem) = revalidate_source(&folder, &item).await {
            let message = problem.detail.unwrap_or(problem.title);
            failures.push(ManualImportFailure {
                path: item.relative,
                code: importer::FailureReason::of(&message).code().to_owned(),
                message,
            });
            continue;
        }
        if let Err(problem) = recheck_prepared_quality(&state, &item).await {
            let message = problem.detail.unwrap_or(problem.title);
            failures.push(ManualImportFailure {
                path: item.relative,
                code: importer::FailureReason::of(&message).code().to_owned(),
                message,
            });
            continue;
        }
        let outcome = match &item.target {
            PreparedTarget::Movie {
                movie_id,
                library_id,
                profile_id,
                quality_id,
            } => {
                let download = synthetic_download(
                    Some(*movie_id),
                    None,
                    *profile_id,
                    *quality_id,
                    &item.release_title,
                    &item.source,
                    item.size,
                );
                match importer::import_manual_movie(&context, &download, &item.identity).await {
                    Ok(outcome) => {
                        state.publish_movie_changed_in_library(*movie_id, *library_id);
                        let file_ids = outcome.file_id.into_iter().collect();
                        imported.push(ManualImported {
                            path: item.relative.clone(),
                            target_kind: "movie".to_owned(),
                            target_id: *movie_id,
                            file_ids,
                            targets: outcome
                                .target
                                .map(|path| vec![path.to_string_lossy().into_owned()])
                                .unwrap_or_default(),
                            already: outcome.already,
                            is_upgrade: outcome.is_upgrade,
                        });
                        continue;
                    }
                    Err(error) => error,
                }
            }
            PreparedTarget::Show {
                show_id,
                library_id,
                profile_id,
                quality_id,
                episode_ids,
            } => {
                let download = synthetic_download(
                    None,
                    Some(*show_id),
                    *profile_id,
                    *quality_id,
                    &item.release_title,
                    &item.source,
                    item.size,
                );
                let mappings = [TvManualMapping {
                    source: item.source.to_string_lossy().into_owned(),
                    episode_ids: episode_ids.clone(),
                }];
                match importer::import_manual_tv(&context, &download, &mappings, &item.identity)
                    .await
                {
                    Ok(outcome) => {
                        state.publish_show_changed_in_library(*show_id, *library_id);
                        imported.push(ManualImported {
                            path: item.relative.clone(),
                            target_kind: "show".to_owned(),
                            target_id: *show_id,
                            file_ids: outcome.files.iter().map(|file| file.file_id).collect(),
                            targets: outcome
                                .targets
                                .iter()
                                .map(|path| path.to_string_lossy().into_owned())
                                .collect(),
                            already: outcome.already,
                            is_upgrade: outcome.files.iter().any(|file| file.is_upgrade),
                        });
                        continue;
                    }
                    Err(error) => error,
                }
            }
        };
        let message = outcome.to_string();
        failures.push(ManualImportFailure {
            path: item.relative,
            code: importer::FailureReason::of(&message).code().to_owned(),
            message,
        });
    }
    let event = Event::new("import.manual")
        .target("import", folder.to_string_lossy().into_owned())
        .data(json!({
            "path": folder.to_string_lossy(),
            "files": body.files.len(),
            "imported": imported.len(),
            "failed": failures.len(),
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(ManualImportResult {
        imported,
        failed: failures,
    }))
}

#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueMatchFile {
    /// Video file path relative to the download's content folder.
    pub path: String,
    /// Episodes the file covers.
    pub episode_ids: Vec<i32>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueFile {
    /// Relative to the download's content folder, with `/` between the parts.
    pub path: String,
    pub name: String,
    pub size: i64,
    /// Episodes chosen for this file by an earlier match attempt.
    pub episode_ids: Vec<i32>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueFiles {
    pub download_id: i32,
    pub release_title: String,
    pub movie_id: Option<i32>,
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    pub files: Vec<QueueFile>,
}

struct QueueSource {
    canonical_root: PathBuf,
    /// Canonical path to relative path and size, sorted by relative path.
    files: Vec<(PathBuf, String, String, i64)>,
}

async fn queue_source(
    state: &AppState,
    download: &downloads::Model,
) -> Result<QueueSource, Problem> {
    let client = match download.download_client_id {
        Some(id) => db::download_clients::find(&state.db, id)
            .await
            .map_err(failed)?,
        None => None,
    };
    let content_path = download.content_path.as_deref().ok_or_else(|| {
        Problem::conflict("path_missing", "The download's source path is missing")
    })?;
    let content = crate::import_sources::local_path(
        client
            .as_ref()
            .and_then(|client| client.model.remote_path.as_deref()),
        client
            .as_ref()
            .and_then(|client| client.model.local_path.as_deref()),
        content_path,
    );
    let local_root = client
        .as_ref()
        .and_then(|client| client.model.local_path.as_deref())
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    tokio::task::spawn_blocking(move || {
        let content_path = PathBuf::from(&content);
        let metadata = std::fs::metadata(&content_path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                Problem::conflict("path_missing", "The download's source path is missing")
            }
            _ => Problem::conflict(
                "path_unreadable",
                "The download's source path cannot be read",
            ),
        })?;
        let canonical = std::fs::canonicalize(&content_path).map_err(|_| {
            Problem::conflict(
                "path_unreadable",
                "The download's source path cannot be read",
            )
        })?;
        if let Some(local_root) = local_root {
            let canonical_root = std::fs::canonicalize(&local_root).map_err(|_| {
                Problem::conflict(
                    "path_unreadable",
                    "The download client's local path cannot be read",
                )
            })?;
            if !canonical.starts_with(&canonical_root) {
                return Err(Problem::conflict(
                    "path_outside",
                    "The download's source path is outside the download client's local path",
                ));
            }
        }
        let (root, videos) = if metadata.is_file() {
            let root = canonical
                .parent()
                .map(FsPath::to_path_buf)
                .ok_or_else(Problem::internal)?;
            let name = canonical
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !is_movie_video(&name) || importer::is_sample(&name) {
                return Ok(QueueSource {
                    canonical_root: root,
                    files: Vec::new(),
                });
            }
            (root, vec![canonical])
        } else if metadata.is_dir() {
            let videos = match importer::find_source_videos(&canonical) {
                Ok(videos) => videos,
                Err(importer::ImportError::NoVideo(_)) => Vec::new(),
                Err(_) => {
                    return Err(Problem::conflict(
                        "path_unreadable",
                        "The download's source folder cannot be read",
                    ));
                }
            };
            (canonical, videos)
        } else {
            return Err(Problem::conflict(
                "path_unreadable",
                "The download's source path is not a file or folder",
            ));
        };
        let mut files = Vec::new();
        for video in videos {
            let canonical = std::fs::canonicalize(&video).map_err(|_| {
                Problem::conflict(
                    "path_unreadable",
                    "A video file of the download cannot be read",
                )
            })?;
            if !canonical.starts_with(&root) {
                return Err(Problem::conflict(
                    "path_outside",
                    "A video file resolves outside the download's folder",
                ));
            }
            let metadata = std::fs::metadata(&canonical).map_err(|_| {
                Problem::conflict(
                    "path_unreadable",
                    "A video file of the download cannot be read",
                )
            })?;
            if !metadata.is_file() {
                continue;
            }
            let name = canonical
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            files.push((
                canonical,
                relative_slash(&root, &video),
                name,
                i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            ));
        }
        files.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(QueueSource {
            canonical_root: root,
            files,
        })
    })
    .await
    .map_err(failed)?
}

/// Lists the video files of a failed download so the Activity page can map
/// each one to episodes.
#[utoipa::path(
    get,
    path = "/api/v1/queue/{id}/files",
    tag = "queue",
    params(("id" = i32, Path, description = "Download id")),
    responses(
        (status = 200, description = "The video files of the download", body = QueueFiles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such download or show", body = Problem),
        (status = 409, description = "The download is not in `importFailed`, or its source path is missing", body = Problem),
    )
)]
pub async fn queue_files(
    caller: Require<crate::access::QueueManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<QueueFiles>, Problem> {
    let download = db::downloads::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    if download.state != "importFailed" {
        return Err(Problem::conflict(
            "not_import_failed",
            "Only a download whose import failed can be matched",
        ));
    }
    let root_folder_id = match (download.movie_id, download.show_id) {
        (Some(movie_id), _) => {
            db::movies::find(&state.db, movie_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?
                .model
                .root_folder_id
        }
        (None, Some(show_id)) => {
            db::shows::find(&state.db, show_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?
                .root_folder_id
        }
        (None, None) => return Err(Problem::not_found()),
    };
    crate::access::ensure_root_folder_access(
        &state,
        &caller,
        Permission::QueueManage,
        root_folder_id,
    )
    .await?;
    let show_title = match download.show_id {
        Some(show_id) => Some(
            db::shows::find(&state.db, show_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?
                .title,
        ),
        None => None,
    };
    let source = queue_source(&state, &download).await?;
    let saved = importer::saved_tv_mappings(&download);
    let files = source
        .files
        .into_iter()
        .map(|(canonical, relative, name, size)| {
            let episode_ids = saved
                .iter()
                .find(|mapping| FsPath::new(&mapping.source) == canonical.as_path())
                .map(|mapping| mapping.episode_ids.clone())
                .unwrap_or_default();
            QueueFile {
                path: relative,
                name,
                size,
                episode_ids,
            }
        })
        .collect();
    Ok(Json(QueueFiles {
        download_id: download.id,
        release_title: download.release_title,
        movie_id: download.movie_id,
        show_id: download.show_id,
        show_title,
        files,
    }))
}

/// Validates a failed show download's per-file mapping and turns it into the
/// importer's stored mapping. Paths must be relative to the download's
/// content folder and resolve to one of its video files.
pub(crate) async fn validate_queue_files(
    state: &AppState,
    download: &downloads::Model,
    files: &[QueueMatchFile],
) -> Result<Vec<TvManualMapping>, Problem> {
    if files.is_empty() {
        return Err(Problem::validation(
            "files",
            "must list at least one file to import",
        ));
    }
    let source = queue_source(state, download).await?;
    let allowed: HashMap<PathBuf, String> = source
        .files
        .into_iter()
        .map(|(canonical, relative, _, _)| (canonical, relative))
        .collect();
    if allowed.is_empty() {
        return Err(Problem::conflict(
            "no_video",
            "The download holds no video file",
        ));
    }
    let canonical_root = source.canonical_root;
    let files = files.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut seen_paths = HashSet::new();
        let mut seen_episodes = HashSet::new();
        let mut mappings = Vec::new();
        for file in files {
            let relative = safe_relative(&file.path)?;
            let joined = canonical_root.join(&relative);
            let canonical = std::fs::canonicalize(&joined).map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => {
                    Problem::validation("files", "must name an existing file")
                }
                _ => Problem::validation("files", "cannot be read"),
            })?;
            if !canonical.starts_with(&canonical_root) {
                return Err(Problem::validation(
                    "files",
                    "must stay inside the download's folder",
                ));
            }
            if !allowed.contains_key(&canonical) {
                return Err(Problem::validation(
                    "files",
                    "must name a video file of the download",
                ));
            }
            if !seen_paths.insert(canonical.clone()) {
                return Err(Problem::validation(
                    "files",
                    "lists the same file more than once",
                ));
            }
            let mut episode_ids = Vec::new();
            for id in &file.episode_ids {
                if !seen_episodes.insert(*id) {
                    return Err(Problem::validation(
                        "episodeIds",
                        &format!("episode {id} is assigned to more than one file"),
                    ));
                }
                if !episode_ids.contains(id) {
                    episode_ids.push(*id);
                }
            }
            if episode_ids.is_empty() {
                return Err(Problem::validation(
                    "episodeIds",
                    "must list at least one episode for each file",
                ));
            }
            mappings.push(TvManualMapping {
                source: canonical.to_string_lossy().into_owned(),
                episode_ids,
            });
        }
        Ok(mappings)
    })
    .await
    .map_err(failed)?
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::extract::State as AxumState;
    use db::movies::{Metadata, NewFile, NewMovie};
    use unseenarr_core::permission::EffectivePermissions;

    use super::*;

    fn caller() -> Caller {
        Caller::new(
            "tester",
            EffectivePermissions::new(false, ["import:run", "library:read"]),
            None,
            None,
        )
    }

    async fn seed_movie(state: &AppState, root_path: &str) -> (i32, i32) {
        let root = db::root_folders::create_for_kind(
            &state.db,
            root_path.to_owned(),
            db::profiles::MOVIE,
        )
        .await
        .unwrap();
        let profile = db::profiles::list_for_kind(&state.db, db::profiles::MOVIE)
            .await
            .unwrap()
            .into_iter()
            .find(|profile| profile.name == "Any")
            .expect("the seeded Any movie profile");
        let movie = db::movies::create(
            &state.db,
            NewMovie {
                metadata: Metadata {
                    tmdb_id: 603,
                    imdb_id: None,
                    title: "The Matrix".into(),
                    original_title: None,
                    original_language: None,
                    sort_title: "matrix".into(),
                    year: 1999,
                    overview: None,
                    runtime: None,
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: root.id,
                folder_name: "The Matrix (1999)".into(),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
        (movie.model.id, movie.profiles[0].id)
    }

    fn request(folder: &FsPath, path: &str, movie_id: i32, quality_id: i32) -> ManualImportRequest {
        ManualImportRequest {
            path: folder.to_string_lossy().into_owned(),
            files: vec![ManualImportFile {
                path: path.to_owned(),
                target_kind: db::profiles::MOVIE.to_owned(),
                movie_id: Some(movie_id),
                show_id: None,
                profile_id: None,
                episode_ids: Vec::new(),
                quality_id: Some(quality_id),
            }],
        }
    }

    #[tokio::test]
    async fn manual_import_rechecks_quality_under_the_title_lock() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let library = tempfile::tempdir().unwrap();
        let (movie_id, profile_id) =
            seed_movie(&state, &library.path().to_string_lossy()).await;
        let incoming = library.path().join("incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        std::fs::write(incoming.join("lower.mkv"), b"low video").unwrap();

        let guard = state
            .grabs
            .acquire(&crate::grab::movie_title_lock_key(movie_id))
            .await;
        let task_state = state.clone();
        let request = request(&incoming, "lower.mkv", movie_id, 4);
        let mut task = tokio::spawn(async move {
            import_manual(
                Require::<ImportRun>::for_test(caller()),
                AxumState(task_state),
                ClientIp::default(),
                Json(request),
            )
            .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(800), &mut task)
                .await
                .is_err(),
            "a manual import waits for the title lock"
        );

        // Another import records a better file while the manual import waits.
        let added = db::movies::adopt_files(
            &state.db,
            movie_id,
            &[NewFile {
                relative_path: "existing.1080p.mkv".into(),
                size: 1,
                quality_id: 7,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            }],
        )
        .await
        .unwrap();
        db::movies::set_managed_file(&state.db, profile_id, Some(added[0]))
            .await
            .unwrap();
        drop(guard);

        let result = task.await.unwrap().unwrap().0;
        assert!(result.imported.is_empty(), "nothing must be imported");
        assert_eq!(result.failed.len(), 1);
        assert!(
            result.failed[0].message.contains("lower than"),
            "{}",
            result.failed[0].message
        );
        let files = db::movies::files_of(&state.db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].quality_id, 7);
        assert!(
            !library
                .path()
                .join("The Matrix (1999)/lower.mkv")
                .exists()
        );
    }

    #[tokio::test]
    async fn manual_import_refuses_a_source_swapped_while_it_waits_for_the_title_lock() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let library = tempfile::tempdir().unwrap();
        let (movie_id, _profile_id) =
            seed_movie(&state, &library.path().to_string_lossy()).await;
        let incoming = library.path().join("incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        let source = incoming.join("movie.mkv");
        std::fs::write(&source, b"first").unwrap();

        let guard = state
            .grabs
            .acquire(&crate::grab::movie_title_lock_key(movie_id))
            .await;
        let task_state = state.clone();
        let request = request(&incoming, "movie.mkv", movie_id, 4);
        let mut task = tokio::spawn(async move {
            import_manual(
                Require::<ImportRun>::for_test(caller()),
                AxumState(task_state),
                ClientIp::default(),
                Json(request),
            )
            .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(800), &mut task)
                .await
                .is_err(),
            "a manual import waits for the title lock"
        );
        std::fs::remove_file(&source).unwrap();
        std::fs::write(&source, b"a different file entirely").unwrap();
        drop(guard);

        let result = task.await.unwrap().unwrap().0;
        assert!(result.imported.is_empty(), "nothing must be imported");
        assert_eq!(result.failed.len(), 1);
        assert!(
            result.failed[0].message.contains("changed"),
            "{}",
            result.failed[0].message
        );
        assert!(
            db::movies::files_of(&state.db, movie_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn manual_import_refuses_a_source_swapped_to_a_symlink() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let library = tempfile::tempdir().unwrap();
        let (movie_id, _profile_id) =
            seed_movie(&state, &library.path().to_string_lossy()).await;
        let incoming = library.path().join("incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        let source = incoming.join("movie.mkv");
        std::fs::write(&source, b"first").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("outside.mkv");
        std::fs::write(&target, b"outside bytes").unwrap();

        let guard = state
            .grabs
            .acquire(&crate::grab::movie_title_lock_key(movie_id))
            .await;
        let task_state = state.clone();
        let request = request(&incoming, "movie.mkv", movie_id, 4);
        let mut task = tokio::spawn(async move {
            import_manual(
                Require::<ImportRun>::for_test(caller()),
                AxumState(task_state),
                ClientIp::default(),
                Json(request),
            )
            .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(800), &mut task)
                .await
                .is_err(),
            "a manual import waits for the title lock"
        );
        std::fs::remove_file(&source).unwrap();
        std::os::unix::fs::symlink(&target, &source).unwrap();
        drop(guard);

        let result = task.await.unwrap().unwrap().0;
        assert!(result.imported.is_empty(), "nothing must be imported");
        assert_eq!(result.failed.len(), 1);
        assert!(
            result.failed[0].message.contains("symbolic link"),
            "{}",
            result.failed[0].message
        );
        assert!(
            db::movies::files_of(&state.db, movie_id)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
