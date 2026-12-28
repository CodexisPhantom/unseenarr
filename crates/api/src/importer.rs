//! Importing completed downloads into the library (docs/09-filesystem.md,
//! "Import").
//!
//! The importer is idempotent: it records the target file before the download
//! leaves `Importing`, so a retry after any step finds the recorded file and
//! does not place a second one.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use better_auth::seaorm::sea_orm::DatabaseConnection;
use db::entities::downloads;
use serde::{Deserialize, Serialize};
use unseenarr_core::backfill::file_languages;
use unseenarr_core::custom_format::{
    CustomFormat, MediaKind, Specification, release_info_from_parsed, release_language_ids,
};
use unseenarr_core::library::{is_extras_folder, is_movie_video};
use unseenarr_core::naming::{
    CustomFormatFacts, FileFacts, MediaFacts, MovieFacts, NamingConfig, QualityFacts,
};
use unseenarr_core::quality::Quality;
use unseenarr_core::release::{self, Audio, Codec, Hdr, ParsedRelease};

use crate::AppState;

/// Database setting: keep a hardlink to a torrent instead of copying.
pub const USE_HARDLINKS: &str = "import.use_hardlinks";
/// Database setting: skip the free-space check.
pub const SKIP_FREE_SPACE_CHECK: &str = "import.skip_free_space_check";
/// Database setting: extensions of the sidecar files imported with a video.
pub const EXTRA_FILE_EXTENSIONS: &str = "import.extra_file_extensions";

#[cfg(unix)]
const CROSS_DEVICE_ERROR: i32 = 18;
#[cfg(windows)]
const CROSS_DEVICE_ERROR: i32 = 17;

/// Why an import failed. The message is stored on the download row, so it
/// names the path or disk problem.
#[derive(Debug)]
pub enum ImportError {
    NotFound(String),
    /// The source is a folder that holds no video file.
    NoVideo(String),
    Invalid(String),
    Failed(String),
    Io(io::Error),
}

impl ImportError {
    /// Whether a source scan failed the way a completed move import leaves
    /// the source. `find_source_video` and `find_source_videos` return
    /// `NotFound` only when the source path itself is gone, and `NoVideo`
    /// only when the source folder holds no video file. Those are the two
    /// outcomes a move import explains. Every other scan error (an I/O
    /// error, or a source that is present but is not a video file) says
    /// nothing about an earlier move, so the move-retry fallback in the
    /// importers must not treat it as one.
    fn source_gone_after_move(&self) -> bool {
        matches!(self, Self::NotFound(_) | Self::NoVideo(_))
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(message)
            | Self::NoVideo(message)
            | Self::Invalid(message)
            | Self::Failed(message) => f.write_str(message),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ImportError {}

/// Why an import failed, as a stable code the API and the web UI switch on.
/// The stored `downloads.error` message stays readable; the code is derived
/// from it, so a row written before the codes existed still classifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    PathMissing,
    DiskFull,
    Collision,
    NoVideo,
    NoMatch,
    Other,
}

impl FailureReason {
    /// Every reason, for the message table and its test.
    pub const ALL: [Self; 6] = [
        Self::PathMissing,
        Self::DiskFull,
        Self::Collision,
        Self::NoVideo,
        Self::NoMatch,
        Self::Other,
    ];

    /// Stable machine-readable code.
    pub fn code(self) -> &'static str {
        match self {
            Self::PathMissing => "pathMissing",
            Self::DiskFull => "diskFull",
            Self::Collision => "collision",
            Self::NoVideo => "noVideo",
            Self::NoMatch => "noMatch",
            Self::Other => "other",
        }
    }

    /// Readable message, used when a row carries no stored error.
    pub fn message(self) -> &'static str {
        match self {
            Self::PathMissing => "the download's source path is missing",
            Self::DiskFull => "there is not enough free space to import the download",
            Self::Collision => "a different file already exists at the target path",
            Self::NoVideo => "the download holds no movie video file",
            Self::NoMatch => "no file in the download matched a movie",
            Self::Other => "the import failed",
        }
    }

    /// Classifies a stored `downloads.error` message.
    pub fn of(error: &str) -> Self {
        let error = error.to_ascii_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| error.contains(needle));
        if error.contains("not enough free space") {
            Self::DiskFull
        } else if error.contains("already exists") {
            Self::Collision
        } else if error.contains("no match") {
            Self::NoMatch
        } else if has(&[
            "no movie video file",
            "not a movie video file",
            "neither a file nor a directory",
        ]) {
            Self::NoVideo
        } else if has(&[
            "does not exist",
            "no such file",
            "cannot find the file",
            "cannot find the path",
            "is missing",
        ]) {
            Self::PathMissing
        } else {
            Self::Other
        }
    }
}

impl From<io::Error> for ImportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn failed(error: impl fmt::Display) -> ImportError {
    ImportError::Failed(error.to_string())
}

fn join_failed(error: tokio::task::JoinError) -> ImportError {
    ImportError::Failed(format!("the import task failed: {error}"))
}

/// `MovieError` carries no message of its own yet.
fn movie_failed(error: db::movies::MovieError) -> ImportError {
    match error {
        db::movies::MovieError::Db(error) => failed(error),
        other => ImportError::Failed(format!("{other:?}")),
    }
}

/// `ShowError` carries no message of its own yet.
fn show_failed(error: db::shows::ShowError) -> ImportError {
    match error {
        db::shows::ShowError::Db(error) => failed(error),
        other => ImportError::Failed(format!("{other:?}")),
    }
}

/// A file the import replaced, for the webhook `deletedFiles` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedFile {
    pub id: i32,
    pub relative_path: String,
    pub size: i64,
    pub quality_id: i32,
    pub release_group: Option<String>,
    pub scene_name: Option<String>,
    pub added_at: String,
}

impl DeletedFile {
    fn of(file: &db::entities::movie_files::Model) -> Self {
        Self {
            id: file.id,
            relative_path: file.relative_path.clone(),
            size: file.size,
            quality_id: file.quality_id,
            release_group: file.release_group.clone(),
            scene_name: file.scene_name.clone(),
            added_at: file.added_at.clone(),
        }
    }

    fn of_episode(file: &db::entities::episode_files::Model) -> Self {
        Self {
            id: file.id,
            relative_path: file.relative_path.clone(),
            size: file.size,
            quality_id: file.quality_id,
            release_group: file.release_group.clone(),
            scene_name: file.scene_name.clone(),
            added_at: file.added_at.clone(),
        }
    }
}

/// What one successful import placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub movie_id: i32,
    /// None when an earlier attempt recorded the file already.
    pub file_id: Option<i32>,
    pub target: Option<PathBuf>,
    pub hardlinked: bool,
    pub already: bool,
    /// The import replaced an earlier managed file of this profile.
    pub is_upgrade: bool,
    /// Files a previous import of the same profile left behind.
    pub deleted_files: Vec<DeletedFile>,
    /// Files skipped with their reason, for the history and notification.
    pub skipped: Vec<String>,
    /// Sidecars left untouched because their destination already existed.
    pub skipped_sidecars: Vec<PathBuf>,
}

/// One file a show import placed, with the files it replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvFileOutcome {
    pub file_id: i32,
    /// Episode files removed because this file took over their episodes.
    pub deleted_files: Vec<DeletedFile>,
    /// The file replaced another one, whether or not that one left the disk.
    pub is_upgrade: bool,
    /// Discard warnings for the files this file replaced.
    pub warnings: Vec<String>,
}

/// What one successful show import placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvOutcome {
    pub show_id: i32,
    pub files: Vec<TvFileOutcome>,
    pub targets: Vec<PathBuf>,
    pub hardlinked: bool,
    pub already: bool,
    /// Files skipped with their reason, for the history and notification.
    pub skipped: Vec<String>,
    /// Sidecars left untouched because their destination already existed.
    pub skipped_sidecars: Vec<PathBuf>,
}

/// What one [`run_pending`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub imported: usize,
    pub failed: usize,
}

pub(crate) struct ImportClaim<'a> {
    state: &'a AppState,
    id: i32,
}

impl<'a> ImportClaim<'a> {
    pub(crate) fn try_new(state: &'a AppState, id: i32) -> Option<Self> {
        let mut active = state
            .import_in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        active.insert(id).then(|| Self { state, id })
    }
}

impl Drop for ImportClaim<'_> {
    fn drop(&mut self) {
        self.state
            .import_in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// The inputs of one import, with the settings resolved.
pub(crate) struct Context<'a> {
    pub(crate) db: &'a DatabaseConnection,
    pub(crate) naming: NamingConfig,
    pub(crate) use_hardlinks: bool,
    pub(crate) skip_free_space: bool,
    pub(crate) recycle_bin: Option<PathBuf>,
    pub(crate) extra_file_extensions: Vec<String>,
    pub(crate) locks: crate::grab::ProfileLocks,
}

/// The hardlink outcome of one placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub hardlinked: bool,
    pub cross_device: bool,
}

/// The planned placements of one import, stored on the download row before
/// any file moves (issue #556). A retry with a missing source uses the stored
/// relative target to finish the record that the stopped or failed write did
/// not make.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ImportPlan {
    #[serde(default)]
    files: Vec<PlannedFile>,
    /// Episode choices for a failed show import matched by hand. They stay on
    /// the download row so a retry keeps the user's mapping.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    manual: Vec<TvManualMapping>,
}

/// One video file of a show download and the episodes the user chose for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvManualMapping {
    /// Absolute path of the source video file.
    pub source: String,
    pub episode_ids: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PlannedFile {
    source: String,
    relative_path: String,
    #[serde(default)]
    episode_ids: Vec<i32>,
    #[serde(default)]
    release_group: Option<String>,
    #[serde(default)]
    scene_name: Option<String>,
    /// The same-name file row this entry replaces, while that row still
    /// exists. A retry uses it to finish the replacement.
    #[serde(default)]
    old_file_id: Option<i32>,
}

impl ImportPlan {
    fn of(download: &downloads::Model) -> Self {
        let Some(value) = download.import_plan.as_ref() else {
            return Self::default();
        };
        match serde_json::from_value::<Self>(value.clone()) {
            Ok(plan) => plan,
            Err(error) => {
                tracing::warn!(
                    download = download.id,
                    %error,
                    "could not read the import plan"
                );
                Self::default()
            }
        }
    }
}

/// The per-file episode mapping stored by a failed show match.
pub(crate) fn saved_tv_mappings(download: &downloads::Model) -> Vec<TvManualMapping> {
    ImportPlan::of(download).manual
}

async fn save_import_plan(
    db: &DatabaseConnection,
    download_id: i32,
    plan: &ImportPlan,
) -> Result<(), ImportError> {
    let value = serde_json::to_value(plan).map_err(failed)?;
    db::downloads::set_import_plan(db, download_id, Some(value))
        .await
        .map_err(failed)
}

async fn clear_import_plan(db: &DatabaseConnection, download_id: i32) -> Result<(), ImportError> {
    db::downloads::set_import_plan(db, download_id, None)
        .await
        .map_err(failed)
}

/// The stored import plan value for a manual show file mapping. Earlier
/// planned placements are cleared because the mapping replaces them.
pub(crate) fn tv_mapping_plan(
    mappings: &[TvManualMapping],
) -> Result<serde_json::Value, ImportError> {
    let plan = ImportPlan {
        files: Vec::new(),
        manual: mappings.to_vec(),
    };
    serde_json::to_value(plan).map_err(failed)
}

/// Whether a failed placement lost its source. Only a missing path says the
/// move happened; an existing source or a transient metadata error does not.
fn source_gone(path: &Path) -> bool {
    matches!(
        std::fs::metadata(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    )
}

async fn clear_plan_unless_source_gone(
    db: &DatabaseConnection,
    download_id: i32,
    source: &Path,
) -> Result<(), ImportError> {
    if !source_gone(source) {
        clear_import_plan(db, download_id).await?;
    }
    Ok(())
}

/// Whether a setting is on: the environment override wins over the table.
pub(crate) async fn setting(state: &AppState, key: &str, default: bool) -> bool {
    if let Some(value) = state.settings_overrides.get(key) {
        return !matches!(
            value.expose().trim().to_ascii_lowercase().as_str(),
            "false" | "0" | "no"
        );
    }
    db::settings::get_bool(&state.db, key)
        .await
        .ok()
        .flatten()
        .unwrap_or(default)
}

/// Splits a comma separated extension list: trimmed, lowercase, no leading
/// dot, no empty or repeated entries.
pub(crate) fn parse_extensions(raw: &str) -> Vec<String> {
    let mut extensions: Vec<String> = Vec::new();
    for token in raw.split(',') {
        let token = token.trim().trim_start_matches('.').to_ascii_lowercase();
        if !token.is_empty() && !extensions.contains(&token) {
            extensions.push(token);
        }
    }
    extensions
}

/// The extensions of the sidecar files to import: the environment override
/// wins over the table, and subtitles are the default.
pub(crate) async fn extra_file_extensions(state: &AppState) -> Vec<String> {
    let raw = match state.settings_overrides.get(EXTRA_FILE_EXTENSIONS) {
        Some(value) => Some(value.expose().to_owned()),
        None => db::settings::get_string(&state.db, EXTRA_FILE_EXTENSIONS)
            .await
            .ok()
            .flatten(),
    };
    parse_extensions(&raw.unwrap_or_else(|| unseenarr_core::subtitle::EXTENSIONS.join(",")))
}

/// Describes a download folder and a root folder on different filesystems,
/// where hardlinks are impossible. None when every pair is compatible or a
/// path cannot be checked yet.
pub async fn filesystem_warning(state: &AppState) -> Option<String> {
    let folders = db::root_folders::list(&state.db).await.ok()?;
    let clients = db::download_clients::list(&state.db).await.ok()?;
    let mut warnings = Vec::new();
    for client in clients.iter().filter(|client| client.model.enabled) {
        let Some(local) = client.model.local_path.as_deref() else {
            continue;
        };
        let Some(download_device) = device(local) else {
            continue;
        };
        for folder in &folders {
            let Some(folder_device) = device(&folder.path) else {
                continue;
            };
            if folder_device != download_device {
                warnings.push(format!(
                    "{} uses a different filesystem from root folder {}. Files are copied because hardlinks cannot cross filesystems.",
                    local, folder.path
                ));
            }
        }
    }
    warnings.sort();
    warnings.dedup();
    (!warnings.is_empty()).then(|| warnings.join(" "))
}

/// The device of a path, found through its nearest existing ancestor so a
/// download path that does not exist yet still answers.
fn device(path: &str) -> Option<String> {
    let mut probe = Path::new(path);
    while !probe.exists() {
        probe = probe.parent()?;
    }
    device_of(probe)
}

#[cfg(unix)]
fn device_of(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|metadata| format!("unix:{}", metadata.dev()))
}

#[cfg(windows)]
fn device_of(path: &Path) -> Option<String> {
    use std::path::Component;
    let canonical = std::fs::canonicalize(path).ok()?;
    match canonical.components().next()? {
        Component::Prefix(prefix) => {
            Some(format!("windows:{}", prefix.as_os_str().to_string_lossy()))
        }
        _ => None,
    }
}

/// Imports every completed download. `Importing` rows are retried too, so a
/// crash in the middle of an import resumes on the next poll.
pub async fn run_pending(state: &AppState) -> Summary {
    let rows = match db::downloads::list_active(&state.db).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "could not list downloads to import");
            return Summary {
                imported: 0,
                failed: 0,
            };
        }
    };
    let plan = match Plan::load(state).await {
        Ok(plan) => plan,
        Err(error) => {
            tracing::warn!(%error, "could not read the import settings");
            return Summary {
                imported: 0,
                failed: 0,
            };
        }
    };
    let mut summary = Summary {
        imported: 0,
        failed: 0,
    };
    for row in rows {
        if !matches!(row.download.state.as_str(), "completed" | "importing") {
            continue;
        }
        if row.download.content_path.is_none() {
            tracing::warn!(
                download = row.download.id,
                "completed download has no content path yet"
            );
            continue;
        }
        let Some(_claim) = ImportClaim::try_new(state, row.download.id) else {
            continue;
        };
        // A queue removal can land between list_active and the claim. Reload the
        // row under the claim so a removed row is never imported.
        let current = match db::downloads::find(&state.db, row.download.id).await {
            Ok(Some(current)) => current,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(download = row.download.id, %error, "could not reload download");
                continue;
            }
        };
        if !matches!(current.state.as_str(), "completed" | "importing") {
            continue;
        }
        let library_id = db::root_folders::find(&state.db, row.root_folder_id)
            .await
            .ok()
            .flatten()
            .map(|folder| folder.library_id);
        if current.state == "completed" {
            let before = current.state.clone();
            match db::downloads::advance(
                &state.db,
                current.id,
                unseenarr_core::download::DownloadState::Importing,
                None,
            )
            .await
            {
                Ok(Some((_, after))) => {
                    publish_state(state, current.id, &before, &after.state, library_id);
                }
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(download = current.id, %error, "could not start import");
                    continue;
                }
            }
        }

        if attempt(state, &plan, &current, &row.title, library_id).await {
            summary.imported += 1;
        } else {
            summary.failed += 1;
        }
    }
    summary
}

/// The importer's settings, read once per run.
pub(crate) struct Plan {
    naming: Option<NamingConfig>,
    use_hardlinks: bool,
    skip_free_space: bool,
    extra_file_extensions: Vec<String>,
    recycle_bin: Option<PathBuf>,
}

impl Plan {
    /// The import context for a manual import, or `None` when the naming
    /// settings cannot be read.
    pub(crate) fn context<'a>(&'a self, state: &'a AppState) -> Option<Context<'a>> {
        Some(Context {
            db: &state.db,
            naming: self.naming.clone()?,
            use_hardlinks: self.use_hardlinks,
            skip_free_space: self.skip_free_space,
            extra_file_extensions: self.extra_file_extensions.clone(),
            recycle_bin: self.recycle_bin.clone(),
            locks: state.grabs.clone(),
        })
    }

    pub(crate) async fn load(state: &AppState) -> io::Result<Self> {
        Ok(Self {
            naming: crate::naming_settings::config(state).await.ok(),
            use_hardlinks: setting(state, USE_HARDLINKS, true).await,
            skip_free_space: setting(state, SKIP_FREE_SPACE_CHECK, false).await,
            extra_file_extensions: extra_file_extensions(state).await,
            recycle_bin: crate::recycle_bin::path(state).await?,
        })
    }
}

/// Runs one post-import subtitle fetch without holding up the import loop,
/// and stops it when shutdown begins (issue #374). The fetch is spawned by
/// the download poll task, so without the token it would escape that
/// task's drain: the poll records its run finished while the fetch goes
/// on, and only the runtime drop stops it, mid-write. `fetch` receives a
/// cloned state to build the future with. Subtitle writes go through a
/// temporary file and a rename (`subtitles::write_subtitle`), so dropping
/// the fetch here leaves at most an orphaned temporary file, never a
/// truncated subtitle at its target path.
fn spawn_fetch_after_import<Fut>(
    state: &AppState,
    kind: &'static str,
    id: i32,
    fetch: impl FnOnce(AppState) -> Fut,
) -> tokio::task::JoinHandle<()>
where
    Fut: std::future::Future<Output = Result<crate::subtitles::Fetch, String>> + Send + 'static,
{
    let shutdown = state.shutdown.clone();
    let fetch = fetch(state.clone());
    tokio::spawn(async move {
        let mut fetch = Box::pin(fetch);
        // `biased`: a fetch that has not started yet must not run at all
        // once shutdown has begun.
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                tracing::info!(kind, id, "subtitle fetch after import interrupted by shutdown");
            }
            result = &mut fetch => {
                if let Err(error) = result {
                    tracing::warn!(kind, id, %error, "subtitle fetch after import failed");
                }
            }
        }
    })
}

/// Imports an `Importing` download and records the outcome: `Imported` with its
/// notifications, or `ImportFailed` with the error. The poll loop and the
/// manual retry both end here, so a retry lands in the same state.
pub(crate) async fn attempt(
    state: &AppState,
    plan: &Plan,
    download: &downloads::Model,
    movie_title: &str,
    library_id: Option<i32>,
) -> bool {
    if download.show_id.is_some() {
        return attempt_tv(state, plan, download, movie_title, library_id).await;
    }
    let Some(naming) = plan.naming.clone() else {
        fail(
            state,
            download.id,
            movie_title,
            "the naming settings could not be read",
            library_id,
        )
        .await;
        return false;
    };
    let context = Context {
        db: &state.db,
        naming,
        use_hardlinks: plan.use_hardlinks,
        skip_free_space: plan.skip_free_space,
        extra_file_extensions: plan.extra_file_extensions.clone(),
        recycle_bin: plan.recycle_bin.clone(),
        locks: state.grabs.clone(),
    };
    match import_with(&context, download.id).await {
        Ok(outcome) => {
            let before = "importing".to_owned();
            match db::downloads::advance(
                &state.db,
                download.id,
                unseenarr_core::download::DownloadState::Imported,
                None,
            )
            .await
            {
                Ok(Some((_, after))) => {
                    publish_state(state, download.id, &before, &after.state, library_id);
                    let mut payload = serde_json::json!({
                        "movieId": outcome.movie_id,
                        "movieTitle": movie_title,
                        "downloadId": download.id,
                        "releaseTitle": download.release_title,
                        "hardlinked": outcome.hardlinked,
                        "fileId": outcome.file_id,
                        "isUpgrade": outcome.is_upgrade,
                        "deletedFiles": outcome.deleted_files.iter().map(|file| serde_json::json!({
                            "id": file.id,
                            "relativePath": file.relative_path,
                            "size": file.size,
                            "qualityId": file.quality_id,
                            "releaseGroup": file.release_group,
                            "sceneName": file.scene_name,
                            "addedAt": file.added_at,
                        })).collect::<Vec<_>>(),
                    });
                    if !outcome.skipped.is_empty() {
                        payload["skipped"] = serde_json::json!(outcome.skipped);
                        payload["message"] = serde_json::json!(outcome.skipped.join("; "));
                    }
                    crate::events::emit(
                        state,
                        "import.completed",
                        payload,
                        crate::events::SYSTEM_ACTOR,
                        Some(&format!("download:{}", download.id)),
                    )
                    .await;
                }
                Ok(None) => {
                    tracing::warn!(download = download.id, "could not finish import");
                }
                Err(error) => {
                    tracing::warn!(download = download.id, %error, "could not finish import");
                }
            }
            match library_id {
                Some(library_id) => {
                    state.publish_movie_changed_in_library(outcome.movie_id, library_id);
                }
                None => state.publish_movie_changed(outcome.movie_id),
            }
            tracing::info!(
                download = download.id,
                movie = outcome.movie_id,
                target = ?outcome.target,
                hardlinked = outcome.hardlinked,
                already = outcome.already,
                skipped = outcome.skipped.len(),
                "download imported"
            );
            // The fetch lock may be held by the scheduled fetch, so it
            // must not hold up the import loop.
            let movie_id = outcome.movie_id;
            spawn_fetch_after_import(state, "movie", movie_id, move |state| async move {
                crate::subtitles::fetch_movie(&state, movie_id).await
            });
            true
        }
        Err(error) => {
            let message = error.to_string();
            tracing::warn!(download = download.id, %error, "download import failed");
            fail(state, download.id, movie_title, &message, library_id).await;
            false
        }
    }
}

/// Attempts a show download and records the outcome, as [`attempt`] does
/// for movies. The naming in messages stays movie-neutral through `title`.
async fn attempt_tv(
    state: &AppState,
    plan: &Plan,
    download: &downloads::Model,
    show_title: &str,
    library_id: Option<i32>,
) -> bool {
    let Some(naming) = plan.naming.clone() else {
        fail(
            state,
            download.id,
            show_title,
            "the naming settings could not be read",
            library_id,
        )
        .await;
        return false;
    };
    let context = Context {
        db: &state.db,
        naming,
        use_hardlinks: plan.use_hardlinks,
        skip_free_space: plan.skip_free_space,
        extra_file_extensions: plan.extra_file_extensions.clone(),
        recycle_bin: plan.recycle_bin.clone(),
        locks: state.grabs.clone(),
    };
    match import_tv_with(&context, download.id).await {
        Ok(outcome) => {
            let before = "importing".to_owned();
            match db::downloads::advance(
                &state.db,
                download.id,
                unseenarr_core::download::DownloadState::Imported,
                None,
            )
            .await
            {
                Ok(Some((_, after))) => {
                    publish_state(state, download.id, &before, &after.state, library_id);
                    // One notification per placed file, as the Sonarr
                    // Download payload carries a single episode file.
                    for file in &outcome.files {
                        let mut payload = serde_json::json!({
                            "showId": outcome.show_id,
                            "showTitle": show_title,
                            "downloadId": download.id,
                            "releaseTitle": download.release_title,
                            "hardlinked": outcome.hardlinked,
                            "fileId": file.file_id,
                            "episodeFileIds": [file.file_id],
                            "isUpgrade": file.is_upgrade,
                            "deletedFiles": file.deleted_files.iter().map(|deleted| serde_json::json!({
                                "id": deleted.id,
                                "relativePath": deleted.relative_path,
                                "size": deleted.size,
                                "qualityId": deleted.quality_id,
                                "releaseGroup": deleted.release_group,
                                "sceneName": deleted.scene_name,
                                "addedAt": deleted.added_at,
                            })).collect::<Vec<_>>(),
                            "skipped": file.warnings,
                        });
                        if !file.warnings.is_empty() {
                            payload["message"] = serde_json::json!(file.warnings.join("; "));
                        }
                        crate::events::emit(
                            state,
                            "import.completed",
                            payload,
                            crate::events::SYSTEM_ACTOR,
                            Some(&format!("download:{}:file:{}", download.id, file.file_id)),
                        )
                        .await;
                    }
                }
                Ok(None) => {
                    tracing::warn!(download = download.id, "could not finish import");
                }
                Err(error) => {
                    tracing::warn!(download = download.id, %error, "could not finish import");
                }
            }
            match library_id {
                Some(library_id) => {
                    state.publish_show_changed_in_library(outcome.show_id, library_id);
                }
                None => state.publish_show_changed(outcome.show_id),
            }
            tracing::info!(
                download = download.id,
                show = outcome.show_id,
                files = outcome.files.len(),
                hardlinked = outcome.hardlinked,
                already = outcome.already,
                skipped = outcome.skipped.len(),
                "show download imported"
            );
            // As for a movie import, fetch the wanted episode subtitles
            // without holding up the import loop.
            let show_id = outcome.show_id;
            spawn_fetch_after_import(state, "show", show_id, move |state| async move {
                crate::subtitles::fetch_show(&state, show_id).await
            });
            true
        }
        Err(error) => {
            let message = error.to_string();
            tracing::warn!(download = download.id, %error, "show download import failed");
            fail(state, download.id, show_title, &message, library_id).await;
            false
        }
    }
}

async fn fail(
    state: &AppState,
    download_id: i32,
    movie_title: &str,
    message: &str,
    library: Option<i32>,
) {
    match db::downloads::advance(
        &state.db,
        download_id,
        unseenarr_core::download::DownloadState::ImportFailed,
        Some(message.to_owned()),
    )
    .await
    {
        Ok(Some((before, after))) => {
            let history = serde_json::json!({
                "movieId": after.movie_id,
                "movieTitle": after.movie_id.map(|_| movie_title),
                "showId": after.show_id,
                "showTitle": after.show_id.map(|_| movie_title),
                "downloadId": download_id,
                "releaseTitle": after.release_title,
                "message": message,
            });
            let episode_id = match after.show_id {
                Some(_) => db::shows::episodes_of_download(&state.db, download_id)
                    .await
                    .ok()
                    .and_then(|episodes| episodes.first().map(|episode| episode.id)),
                None => None,
            };
            let recorded = match after.movie_id {
                Some(movie_id) => {
                    db::history::record_failed(&state.db, movie_id, history.to_string()).await
                }
                None => {
                    db::history::record_failed_show(
                        &state.db,
                        after.show_id,
                        episode_id,
                        history.to_string(),
                    )
                    .await
                }
            };
            if let Err(error) = recorded {
                tracing::warn!(
                    download = download_id,
                    %error,
                    "could not record the import failure in history"
                );
            }
            publish_state(state, download_id, &before.state, &after.state, library);
            crate::events::emit(
                state,
                "import.failed",
                serde_json::json!({
                    "movieId": after.movie_id,
                    "movieTitle": movie_title,
                    "showId": after.show_id,
                    "showTitle": (after.show_id.is_some()).then_some(movie_title),
                    "downloadId": download_id,
                    "releaseTitle": after.release_title,
                    "message": message,
                }),
                crate::events::SYSTEM_ACTOR,
                None,
            )
            .await;
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(download = download_id, %error, "could not record import failure");
        }
    }
}

fn publish_state(
    state: &AppState,
    download_id: i32,
    before: &str,
    after: &str,
    library: Option<i32>,
) {
    match library {
        Some(library_id) => {
            state.publish_download_state_changed_in_library(download_id, before, after, library_id);
        }
        None => state.publish_download_state_changed(download_id, before, after),
    }
}

/// Imports one download with the server's settings.
pub async fn import_one(state: &AppState, download_id: i32) -> Result<Outcome, ImportError> {
    let naming = crate::naming_settings::config(state)
        .await
        .map_err(|problem| ImportError::Failed(problem.detail.unwrap_or(problem.title)))?;
    let context = Context {
        db: &state.db,
        naming,
        use_hardlinks: setting(state, USE_HARDLINKS, true).await,
        skip_free_space: setting(state, SKIP_FREE_SPACE_CHECK, false).await,
        recycle_bin: crate::recycle_bin::path(state).await?,
        extra_file_extensions: extra_file_extensions(state).await,
        locks: state.grabs.clone(),
    };
    import_with(&context, download_id).await
}

struct MovieRepair<'a> {
    movie: &'a db::movies::Movie,
    profile_id: i32,
    root_path: &'a str,
    movie_dir: &'a Path,
    relative: &'a str,
    size: u64,
    source: &'a Path,
    old_file_id: Option<i32>,
}

/// Finishes a movie import whose file was placed by an earlier attempt but
/// whose row write did not finish. The file is already at the target path.
async fn repair_movie_target(
    context: &Context<'_>,
    download: &downloads::Model,
    repair: MovieRepair<'_>,
) -> Result<Outcome, ImportError> {
    let movie_id = repair.movie.model.id;
    let target = crate::movies::movie_file_path(repair.movie_dir, repair.relative)
        .ok_or_else(|| ImportError::Invalid(format!("unsafe file path {:?}", repair.relative)))?;
    let files = db::movies::files_of(context.db, movie_id)
        .await
        .map_err(failed)?;
    if let Some(existing) = files
        .iter()
        .find(|file| same_name(&file.relative_path, repair.relative))
    {
        if existing.movie_profile_id == Some(repair.profile_id) {
            if repair.old_file_id == Some(existing.id) {
                let existing_target =
                    crate::movies::movie_file_path(repair.movie_dir, &existing.relative_path)
                        .ok_or_else(|| {
                            ImportError::Invalid(format!(
                                "unsafe file path {:?}",
                                existing.relative_path
                            ))
                        })?;
                return import_movie_upgrade(
                    context,
                    MovieUpgrade {
                        download,
                        movie: repair.movie,
                        profile_id: repair.profile_id,
                        movie_dir: repair.movie_dir,
                        source: repair.source,
                        target: &existing_target,
                        relative: &existing.relative_path,
                        old: existing,
                        content: download.content_path.as_deref().unwrap_or_default(),
                        move_source: false,
                        expected_source: None,
                    },
                )
                .await;
            }
            return Ok(Outcome {
                movie_id,
                file_id: Some(existing.id),
                target: Some(target),
                hardlinked: false,
                already: true,
                is_upgrade: false,
                deleted_files: Vec::new(),
                skipped: Vec::new(),
                skipped_sidecars: Vec::new(),
            });
        }
        if existing.movie_profile_id.is_none() {
            promote_movie_file(
                context,
                repair.profile_id,
                download,
                repair.source,
                existing,
            )
            .await?;
            let old = files
                .iter()
                .find(|file| {
                    file.movie_profile_id == Some(repair.profile_id) && file.id != existing.id
                })
                .cloned();
            let is_upgrade = old.is_some();
            let (deleted_files, skipped) = remove_movie_old(
                context,
                repair.root_path,
                &repair.movie.model.folder_name,
                old.as_ref(),
                &[],
            )
            .await;
            record_movie_warnings(
                context,
                movie_id,
                download,
                existing,
                download.content_path.as_deref(),
                &skipped,
            )
            .await?;
            return Ok(Outcome {
                movie_id,
                file_id: Some(existing.id),
                target: Some(target),
                hardlinked: false,
                already: true,
                is_upgrade,
                deleted_files,
                skipped,
                skipped_sidecars: Vec::new(),
            });
        }
        return Err(ImportError::Invalid(format!(
            "the target {} already belongs to another profile of this movie",
            target.display()
        )));
    }
    let mut languages = file_languages(repair.relative, &repair.movie.model.folder_name);
    if languages.is_empty() {
        let source_name = repair
            .source
            .file_name()
            .map(|name| name.to_string_lossy().to_string());
        languages = file_languages(
            source_name.as_deref().unwrap_or_default(),
            &download.release_title,
        );
    }
    let sidecar_source = repair.source.to_path_buf();
    let sidecar_target = target.clone();
    let extensions = context.extra_file_extensions.clone();
    let use_hardlinks = context.use_hardlinks;
    let sidecar_result = tokio::task::spawn_blocking(move || {
        import_sidecars(&sidecar_source, &sidecar_target, &extensions, use_hardlinks)
    })
    .await
    .map_err(join_failed)??;
    let (placed_sidecars, skipped_sidecars) = sidecar_result;
    let inserted = db::movies::adopt_files(
        context.db,
        movie_id,
        &[movie_new_file(
            download,
            repair.source,
            repair.relative.to_owned(),
            i64::try_from(repair.size).unwrap_or(i64::MAX),
            languages,
        )],
    )
    .await
    .map_err(movie_failed)?;
    let file_id = match inserted.first().copied() {
        Some(id) => id,
        None => {
            let files = db::movies::files_of(context.db, movie_id)
                .await
                .map_err(failed)?;
            files
                .into_iter()
                .find(|file| file.relative_path == repair.relative)
                .map(|file| file.id)
                .ok_or_else(|| {
                    ImportError::Failed("the imported file could not be recorded".to_owned())
                })?
        }
    };
    db::movies::set_managed_file(context.db, repair.profile_id, Some(file_id))
        .await
        .map_err(movie_failed)?;
    let (video_name, folder) = relative_parts(repair.relative);
    record_placed_sidecars(
        context.db,
        db::subtitles::Target::MovieFile(file_id),
        video_name,
        &placed_sidecars,
        folder,
    )
    .await;
    let old = files
        .iter()
        .find(|file| file.movie_profile_id == Some(repair.profile_id) && file.id != file_id)
        .cloned();
    let is_upgrade = old.is_some();
    let (deleted_files, skipped) = remove_movie_old(
        context,
        repair.root_path,
        &repair.movie.model.folder_name,
        old.as_ref(),
        &placed_sidecars,
    )
    .await;
    let mut history = serde_json::json!({
        "downloadId": download.id,
        "clientDownloadId": download.client_download_id,
        "sourcePath": download.content_path,
        "relativePath": repair.relative,
        "fileId": file_id,
        "qualityId": download.quality_id,
        "size": repair.size,
        "hardlink": false,
        "sidecars": placed_sidecars
            .iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy())
            .collect::<Vec<_>>(),
    });
    if !skipped.is_empty() {
        history["skipped"] = serde_json::json!(skipped);
        history["message"] = serde_json::json!(skipped.join("; "));
    }
    db::history::record_imported(context.db, movie_id, history.to_string())
        .await
        .map_err(failed)?;
    Ok(Outcome {
        movie_id,
        file_id: Some(file_id),
        target: Some(target),
        hardlinked: false,
        already: false,
        is_upgrade,
        deleted_files,
        skipped,
        skipped_sidecars,
    })
}

/// Replaces the same-name movie file of `profile_id` with `source`.
/// The plan has already been stored on the download row. The old target is
/// copied into the recycle bin before the new file is renamed over it, the
/// new sidecars replace collisions with old sidecars, and the database row
/// changes only after the new file and sidecars are in place.
struct MovieUpgrade<'a> {
    download: &'a downloads::Model,
    movie: &'a db::movies::Movie,
    profile_id: i32,
    movie_dir: &'a Path,
    source: &'a Path,
    target: &'a Path,
    relative: &'a str,
    old: &'a db::entities::movie_files::Model,
    content: &'a str,
    move_source: bool,
    expected_source: Option<&'a SourceIdentity>,
}

async fn import_movie_upgrade(
    context: &Context<'_>,
    upgrade: MovieUpgrade<'_>,
) -> Result<Outcome, ImportError> {
    let MovieUpgrade {
        download,
        movie,
        profile_id,
        movie_dir,
        source,
        target,
        relative,
        old,
        content,
        move_source,
        expected_source,
    } = upgrade;
    verify_source_off_thread(source, expected_source).await?;
    let old_subtitles = prepare_old_subtitles(
        context,
        movie_dir,
        target,
        crate::subtitles::VideoFile {
            target: db::subtitles::Target::MovieFile(old.id),
            relative_path: &old.relative_path,
            added_at: &old.added_at,
        },
        crate::subtitles::HistoryOwner::Movie(old.movie_id),
    )
    .await?;
    let sidecar_source = source.to_path_buf();
    let sidecar_target = target.to_path_buf();
    let extensions = context.extra_file_extensions.clone();
    let sidecar_pairs = tokio::task::spawn_blocking(move || {
        upgrade_sidecar_pairs(&sidecar_source, &sidecar_target, &extensions)
    })
    .await
    .map_err(join_failed)??;
    let inspection = inspect_source_off_thread(source, target).await?;
    let source_available = inspection.source_available;
    let size = inspection.size;
    let target_already = !source_available || inspection.same_entry || inspection.same_placement;
    let placement = if target_already {
        if move_source && source_available && !inspection.same_entry {
            remove_moved_source(source, target).await?;
            Placement {
                hardlinked: false,
                cross_device: true,
            }
        } else {
            Placement {
                hardlinked: inspection.hardlinked,
                cross_device: false,
            }
        }
    } else {
        let cleanup_movie_dir = movie_dir.to_path_buf();
        let cleanup_target_dir = target.parent().unwrap_or(movie_dir).to_path_buf();
        tokio::task::spawn_blocking(move || {
            cleanup_import_temp_files(&cleanup_movie_dir, &cleanup_target_dir);
        })
        .await
        .map_err(join_failed)?;
        let source_for_swap = source.to_path_buf();
        let target_for_swap = target.to_path_buf();
        let relative_for_swap = relative.to_owned();
        let bin_for_swap = context.recycle_bin.clone();
        let use_hardlinks = context.use_hardlinks;
        let skip_free_space = context.skip_free_space;
        let expected_for_swap = expected_source.cloned();
        tokio::task::spawn_blocking(move || {
            replace_video_file(
                &source_for_swap,
                &target_for_swap,
                &relative_for_swap,
                bin_for_swap.as_deref(),
                use_hardlinks,
                skip_free_space,
                move_source,
                expected_for_swap.as_ref(),
            )
        })
        .await
        .map_err(join_failed)??
    };

    let (old_subtitles, placed_sidecars, skipped_sidecars) = place_upgrade_sidecars(
        context,
        sidecar_pairs,
        old_subtitles,
        relative.to_owned(),
        target.to_path_buf(),
    )
    .await?;
    swap_failpoint("discard", target)?;
    let mut warnings = Vec::new();
    if let Err(error) = old_subtitles.execute().await {
        tracing::warn!(path = %target.display(), %error, "could not remove the replaced file's subtitles");
        warnings.push(subtitle_removal_warning(&old.relative_path, error));
    }
    swap_failpoint("db", target)?;

    let mut languages = file_languages(relative, &movie.model.folder_name);
    if languages.is_empty() {
        let source_name = source
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        languages = file_languages(&source_name, &download.release_title);
    }
    let file = movie_new_file(
        download,
        source,
        relative.to_owned(),
        i64::try_from(size).unwrap_or(i64::MAX),
        languages,
    );
    let file_id = db::movies::replace_file(context.db, old.id, profile_id, &file)
        .await
        .map_err(movie_failed)?;
    let (video_name, folder) = relative_parts(relative);
    record_placed_sidecars(
        context.db,
        db::subtitles::Target::MovieFile(file_id),
        video_name,
        &placed_sidecars,
        folder,
    )
    .await;
    let mut history = serde_json::json!({
        "downloadId": download.id,
        "clientDownloadId": download.client_download_id,
        "sourcePath": content,
        "relativePath": relative,
        "fileId": file_id,
        "qualityId": download.quality_id,
        "size": size,
        "hardlink": placement.hardlinked,
        "sidecars": placed_sidecars
            .iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy())
            .collect::<Vec<_>>(),
    });
    if !warnings.is_empty() {
        history["skipped"] = serde_json::json!(&warnings);
        history["message"] = serde_json::json!(warnings.join("; "));
    }
    db::history::record_imported(context.db, movie.model.id, history.to_string())
        .await
        .map_err(failed)?;
    Ok(Outcome {
        movie_id: movie.model.id,
        file_id: Some(file_id),
        target: Some(target.to_path_buf()),
        hardlinked: placement.hardlinked,
        already: false,
        is_upgrade: true,
        deleted_files: vec![DeletedFile::of(old)],
        skipped: warnings,
        skipped_sidecars,
    })
}

/// Imports one download. Safe to call again for the same download.
pub(crate) async fn import_with(
    context: &Context<'_>,
    download_id: i32,
) -> Result<Outcome, ImportError> {
    let download = db::downloads::find(context.db, download_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| ImportError::NotFound(format!("download {download_id} does not exist")))?;
    if let Some(movie_id) = download.movie_id {
        let _title_guard = context
            .locks
            .acquire(&crate::grab::movie_title_lock_key(movie_id))
            .await;
        return import_movie_locked(context, &download, true, None).await;
    }
    import_movie_locked(context, &download, true, None).await
}

/// Imports a movie file from the synthetic row of a manual folder import
/// while the caller holds the title lock. A manual import keeps its plan in
/// memory only.
pub(crate) async fn import_manual_movie(
    context: &Context<'_>,
    download: &downloads::Model,
    expected_source: &SourceIdentity,
) -> Result<Outcome, ImportError> {
    import_movie_locked(context, download, false, Some(expected_source)).await
}

async fn import_movie_locked(
    context: &Context<'_>,
    download: &downloads::Model,
    persist_plan: bool,
    expected_source: Option<&SourceIdentity>,
) -> Result<Outcome, ImportError> {
    if download.state == "imported" {
        return Ok(Outcome {
            movie_id: download.movie_id.unwrap_or(0),
            file_id: None,
            target: None,
            hardlinked: false,
            already: true,
            is_upgrade: false,
            deleted_files: Vec::new(),
            skipped: Vec::new(),
            skipped_sidecars: Vec::new(),
        });
    }
    let stored_plan = ImportPlan::of(download);
    let movie_id = download
        .movie_id
        .ok_or_else(|| ImportError::Invalid("the download is not a movie download".to_owned()))?;
    let profile_id = download
        .movie_profile_id
        .ok_or_else(|| ImportError::Invalid("the download has no movie profile".to_owned()))?;
    let movie = db::movies::find(context.db, movie_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| ImportError::NotFound(format!("movie {movie_id} does not exist")))?;
    if !movie
        .profiles
        .iter()
        .any(|profile| profile.id == profile_id)
    {
        return Err(ImportError::Invalid(format!(
            "movie {movie_id} has no profile {profile_id}"
        )));
    }
    let target_facts = if context.naming.rename_movies {
        target_facts(context.db, &movie, download).await?
    } else {
        TargetFacts::default()
    };
    let root = db::root_folders::find(context.db, movie.model.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| {
            ImportError::NotFound(format!(
                "root folder {} does not exist",
                movie.model.root_folder_id
            ))
        })?;
    let client = match download.download_client_id {
        Some(id) => db::download_clients::find(context.db, id)
            .await
            .map_err(failed)?,
        None => None,
    };
    let content_path = download
        .content_path
        .as_deref()
        .ok_or_else(|| ImportError::Invalid("the download has no content path".to_owned()))?;
    let content = crate::import_sources::local_path(
        client
            .as_ref()
            .and_then(|client| client.model.remote_path.as_deref()),
        client
            .as_ref()
            .and_then(|client| client.model.local_path.as_deref()),
        content_path,
    );
    let movie_dir = library_dir(&root.path, &movie.model.folder_name)?;
    let scan = content.clone();
    let source = match tokio::task::spawn_blocking(move || find_source_video(Path::new(&scan)))
        .await
        .map_err(join_failed)?
    {
        Ok(source) => source,
        Err(error) => {
            if !error.source_gone_after_move() {
                return Err(error);
            }
            // A move import takes the source file. The plan written before
            // the move names the exact target, so a retry finishes the row
            // that a stop or failed database write left out (issue #556).
            if let Some(entry) = stored_plan.files.first() {
                let target = crate::movies::movie_file_path(&movie_dir, &entry.relative_path)
                    .ok_or_else(|| {
                        ImportError::Invalid(format!("unsafe file path {:?}", entry.relative_path))
                    })?;
                if !target.exists() {
                    return Err(ImportError::NotFound(format!(
                        "the planned file {} is missing",
                        target.display()
                    )));
                }
                let size = std::fs::metadata(&target)
                    .map(|meta| meta.len())
                    .unwrap_or(0);
                let outcome = repair_movie_target(
                    context,
                    download,
                    MovieRepair {
                        movie: &movie,
                        profile_id,
                        root_path: &root.path,
                        movie_dir: &movie_dir,
                        relative: &entry.relative_path,
                        size,
                        source: Path::new(&entry.source),
                        old_file_id: entry.old_file_id,
                    },
                )
                .await?;
                if persist_plan {
                    clear_import_plan(context.db, download.id).await?;
                }
                return Ok(outcome);
            }
            // A Usenet import moves its file. When an earlier attempt placed
            // and recorded it and then stopped before marking the download
            // imported, the source scan finds nothing left. The recorded
            // file of this profile, added after the grab at the download
            // quality, counts as placed. An unmanaged file recorded by
            // that attempt becomes the managed file, as the existing file
            // branch below does for a source that is still there.
            let known = db::movies::files_of(context.db, movie_id)
                .await
                .map_err(failed)?;
            // An unmanaged candidate must sit at the exact target name,
            // which the content path still gives when it names the moved
            // file. A folder source names no file, so only a managed file
            // counts then. Without this check any same quality file adopted
            // after the grab could be taken for this download's file.
            let content_name = Path::new(&content)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .filter(|name| is_movie_video(name) && !is_sample(name));
            let expected = content_name.as_ref().map(|_| {
                target_name_with(
                    &context.naming,
                    &movie.model,
                    download,
                    Path::new(&content),
                    &target_facts,
                )
            });
            let mut candidate = None;
            for file in &known {
                if file.quality_id != download.quality_id
                    || file.added_at.as_str() < download.grabbed_at.as_str()
                    || (file.movie_profile_id != Some(profile_id)
                        && !(file.movie_profile_id.is_none()
                            && expected
                                .as_deref()
                                .is_some_and(|name| same_name(&file.relative_path, name))))
                {
                    continue;
                }
                let Some(target) = crate::movies::movie_file_path(&movie_dir, &file.relative_path)
                else {
                    continue;
                };
                if target.exists() {
                    candidate = Some((file, target));
                    break;
                }
            }
            let Some((candidate, target)) = candidate else {
                return Err(error);
            };
            let mut deleted_files = Vec::new();
            let mut skipped = Vec::new();
            let mut is_upgrade = false;
            if candidate.movie_profile_id.is_none() {
                promote_movie_file(
                    context,
                    profile_id,
                    download,
                    Path::new(&content),
                    candidate,
                )
                .await?;
                let old = known
                    .iter()
                    .find(|file| {
                        file.movie_profile_id == Some(profile_id) && file.id != candidate.id
                    })
                    .cloned();
                is_upgrade = old.is_some();
                (deleted_files, skipped) = remove_movie_old(
                    context,
                    &root.path,
                    &movie.model.folder_name,
                    old.as_ref(),
                    &[],
                )
                .await;
                record_movie_warnings(
                    context,
                    movie_id,
                    download,
                    candidate,
                    Some(&content),
                    &skipped,
                )
                .await?;
            }
            if persist_plan {
                clear_import_plan(context.db, download.id).await?;
            }
            return Ok(Outcome {
                movie_id,
                file_id: Some(candidate.id),
                target: Some(target),
                hardlinked: false,
                already: true,
                is_upgrade,
                deleted_files,
                skipped,
                skipped_sidecars: Vec::new(),
            });
        }
    };
    verify_source_off_thread(&source, expected_source).await?;
    let name = target_name_with(
        &context.naming,
        &movie.model,
        download,
        &source,
        &target_facts,
    );
    if crate::movies::movie_file_path(&movie_dir, &name).is_none() {
        return Err(ImportError::Invalid(format!(
            "the target path {name:?} is outside the movie folder"
        )));
    }
    let files = db::movies::files_of(context.db, movie_id)
        .await
        .map_err(failed)?;
    let existing = files
        .iter()
        .find(|file| same_name(&file.relative_path, &name));
    let mut relative = name.clone();
    let mut upgrade_old: Option<db::entities::movie_files::Model> = None;

    if let Some(existing) = existing {
        let target = crate::movies::movie_file_path(&movie_dir, &existing.relative_path)
            .ok_or_else(|| {
                ImportError::Invalid(format!("unsafe file path {:?}", existing.relative_path))
            })?;
        if target.exists() {
            if existing.movie_profile_id == Some(profile_id) {
                relative = existing.relative_path.clone();
                let stored_old_id = stored_plan
                    .files
                    .iter()
                    .find(|entry| {
                        entry.source == source.to_string_lossy()
                            || same_name(&entry.relative_path, &relative)
                    })
                    .and_then(|entry| entry.old_file_id);
                let pending_upgrade = stored_old_id == Some(existing.id);
                if same_placement_off_thread(&source, &target).await && !pending_upgrade {
                    if persist_plan {
                        clear_import_plan(context.db, download.id).await?;
                    }
                    return Ok(Outcome {
                        movie_id,
                        file_id: Some(existing.id),
                        target: Some(target),
                        hardlinked: false,
                        already: true,
                        is_upgrade: false,
                        deleted_files: Vec::new(),
                        skipped: Vec::new(),
                        skipped_sidecars: Vec::new(),
                    });
                }
                upgrade_old = Some(existing.clone());
            } else if existing.movie_profile_id.is_none() {
                if !same_placement_off_thread(&source, &target).await {
                    return Err(ImportError::Invalid(format!(
                        "the target {} already exists",
                        target.display()
                    )));
                }
                promote_movie_file(context, profile_id, download, &source, existing).await?;
                let deleted = files
                    .iter()
                    .find(|file| {
                        file.movie_profile_id == Some(profile_id) && file.id != existing.id
                    })
                    .cloned();
                let is_upgrade = deleted.is_some();
                let (deleted_files, skipped) = remove_movie_old(
                    context,
                    &root.path,
                    &movie.model.folder_name,
                    deleted.as_ref(),
                    &[],
                )
                .await;
                record_movie_warnings(
                    context,
                    movie_id,
                    download,
                    existing,
                    Some(&content),
                    &skipped,
                )
                .await?;
                if persist_plan {
                    clear_import_plan(context.db, download.id).await?;
                }
                return Ok(Outcome {
                    movie_id,
                    file_id: Some(existing.id),
                    target: Some(target),
                    hardlinked: false,
                    already: true,
                    is_upgrade,
                    deleted_files,
                    skipped,
                    skipped_sidecars: Vec::new(),
                });
            } else {
                return Err(ImportError::Invalid(format!(
                    "the target {} already belongs to another profile of this movie",
                    target.display()
                )));
            }
        } else {
            return Err(ImportError::Invalid(format!(
                "the recorded file {} is missing",
                target.display()
            )));
        }
    }

    if upgrade_old.is_none() {
        let movie_dir_for_case = movie_dir.clone();
        let relative_for_case = relative.clone();
        relative = tokio::task::spawn_blocking(move || {
            reuse_folder_case(&movie_dir_for_case, &relative_for_case)
        })
        .await
        .map_err(join_failed)?;
        if crate::movies::movie_file_path(&movie_dir, &relative).is_none() {
            return Err(ImportError::Invalid(format!(
                "the target path {relative:?} is outside the movie folder"
            )));
        }
    }
    let plan = ImportPlan {
        files: vec![PlannedFile {
            source: source.to_string_lossy().to_string(),
            relative_path: relative.clone(),
            episode_ids: Vec::new(),
            release_group: None,
            scene_name: None,
            old_file_id: upgrade_old.as_ref().map(|old| old.id),
        }],
        manual: Vec::new(),
    };
    if persist_plan {
        save_import_plan(context.db, download.id, &plan).await?;
    }
    // Usenet clients keep the release in their own folder and never seed, so
    // the import moves it. Torrents keep seeding: hardlink or copy.
    let move_source = client
        .as_ref()
        .is_some_and(|client| client.model.kind == "sabnzbd");
    if let Some(old) = upgrade_old {
        let target =
            crate::movies::movie_file_path(&movie_dir, &old.relative_path).ok_or_else(|| {
                ImportError::Invalid(format!("unsafe file path {:?}", old.relative_path))
            })?;
        let outcome = import_movie_upgrade(
            context,
            MovieUpgrade {
                download,
                movie: &movie,
                profile_id,
                movie_dir: &movie_dir,
                source: &source,
                target: &target,
                relative: &old.relative_path,
                old: &old,
                content: &content,
                move_source,
                expected_source,
            },
        )
        .await?;
        if persist_plan {
            clear_import_plan(context.db, download.id).await?;
        }
        return Ok(outcome);
    }
    let source_for_placement = source.clone();
    let movie_dir_for_placement = movie_dir.clone();
    let target_for_placement = movie_dir.join(&relative);
    let relative_for_placement = relative.clone();
    let use_hardlinks = context.use_hardlinks;
    let skip_free_space = context.skip_free_space;
    let expected_for_placement = expected_source.cloned();
    let placed = tokio::task::spawn_blocking(move || {
        if crate::movies::movie_file_path(&movie_dir_for_placement, &relative_for_placement)
            .is_none()
        {
            return Err(ImportError::Invalid(format!(
                "the target path {relative_for_placement:?} is outside the movie folder"
            )));
        }
        let mut target = target_for_placement;
        let mut placement = None;
        let target_dir = target
            .parent()
            .unwrap_or(&movie_dir_for_placement)
            .to_path_buf();
        let target_name = target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        cleanup_import_temp_files(&movie_dir_for_placement, &target_dir);
        if let Some(found) = existing_target(&target_dir, &target_name)? {
            if !same_placement(&source_for_placement, &found) {
                return Err(ImportError::Invalid(format!(
                    "the target {} already exists",
                    found.display()
                )));
            }
            target = found;
            placement = Some(Placement {
                hardlinked: is_hardlink(&source_for_placement, &target),
                cross_device: false,
            });
        }
        check_path(&target)?;
        let size = std::fs::metadata(&source_for_placement)
            .map_err(|error| {
                ImportError::Io(io::Error::new(
                    error.kind(),
                    format!("{}: {error}", source_for_placement.display()),
                ))
            })?
            .len();
        if placement.is_none() {
            std::fs::create_dir_all(&target_dir).map_err(|error| {
                ImportError::Io(io::Error::new(
                    error.kind(),
                    format!("{}: {error}", target_dir.display()),
                ))
            })?;
            placement = Some(place_checked(
                &source_for_placement,
                &target,
                &target_dir,
                size,
                use_hardlinks,
                skip_free_space,
                move_source,
                expected_for_placement.as_ref(),
            )?);
        }
        Ok((
            size,
            placement.unwrap_or(Placement {
                hardlinked: false,
                cross_device: false,
            }),
            target,
        ))
    })
    .await;
    let (size, placement, target) = match placed {
        Ok(Ok(placed)) => placed,
        Ok(Err(error)) => {
            // The source is still there, so nothing was moved. A plan left
            // behind could later claim a file that was already at the target.
            if persist_plan {
                clear_plan_unless_source_gone(context.db, download.id, &source).await?;
            }
            return Err(error);
        }
        Err(error) => {
            if persist_plan {
                clear_plan_unless_source_gone(context.db, download.id, &source).await?;
            }
            return Err(join_failed(error));
        }
    };
    let sidecar_source = source.clone();
    let sidecar_target = target.clone();
    let extensions = context.extra_file_extensions.clone();
    let sidecar_result = tokio::task::spawn_blocking(move || {
        import_sidecars(&sidecar_source, &sidecar_target, &extensions, use_hardlinks)
    })
    .await
    .map_err(join_failed)??;
    let (placed_sidecars, skipped_sidecars) = sidecar_result;
    let relative = target
        .file_name()
        .map(|name| sibling_relative(&relative, name))
        .unwrap_or(relative);

    let mut languages = file_languages(&relative, &movie.model.folder_name);
    if languages.is_empty() {
        let source_name = source
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        languages = file_languages(&source_name, &download.release_title);
    }
    let inserted = db::movies::adopt_files(
        context.db,
        movie_id,
        &[movie_new_file(
            download,
            &source,
            relative.clone(),
            i64::try_from(size).unwrap_or(i64::MAX),
            languages,
        )],
    )
    .await
    .map_err(movie_failed)?;
    let file_id = match inserted.first().copied() {
        Some(id) => id,
        None => {
            let files = db::movies::files_of(context.db, movie_id)
                .await
                .map_err(failed)?;
            files
                .into_iter()
                .find(|file| file.relative_path == relative)
                .map(|file| file.id)
                .ok_or_else(|| {
                    ImportError::Failed("the imported file could not be recorded".to_owned())
                })?
        }
    };
    let (video_name, folder) = relative_parts(&relative);
    record_placed_sidecars(
        context.db,
        db::subtitles::Target::MovieFile(file_id),
        video_name,
        &placed_sidecars,
        folder,
    )
    .await;
    let old = files
        .iter()
        .find(|file| file.movie_profile_id == Some(profile_id) && file.id != file_id)
        .cloned();
    let is_upgrade = old.is_some();
    db::movies::set_managed_file(context.db, profile_id, Some(file_id))
        .await
        .map_err(movie_failed)?;
    let (deleted_files, skipped) = remove_movie_old(
        context,
        &root.path,
        &movie.model.folder_name,
        old.as_ref(),
        &placed_sidecars,
    )
    .await;

    let mut history = serde_json::json!({
        "downloadId": download.id,
        "clientDownloadId": download.client_download_id,
        "sourcePath": content,
        "relativePath": relative,
        "fileId": file_id,
        "qualityId": download.quality_id,
        "size": size,
        "hardlink": placement.hardlinked,
        "sidecars": placed_sidecars
            .iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy())
            .collect::<Vec<_>>(),
    });
    if !skipped.is_empty() {
        history["skipped"] = serde_json::json!(skipped);
        history["message"] = serde_json::json!(skipped.join("; "));
    }
    db::history::record_imported(context.db, movie_id, history.to_string())
        .await
        .map_err(failed)?;
    if persist_plan {
        clear_import_plan(context.db, download.id).await?;
    }

    Ok(Outcome {
        movie_id,
        file_id: Some(file_id),
        target: Some(target),
        hardlinked: placement.hardlinked,
        already: false,
        is_upgrade,
        deleted_files,
        skipped,
        skipped_sidecars,
    })
}

/// The season a folder name says (`Season 1`, `Specials`), for a file whose
/// own name carries no season.
fn folder_season(name: &str) -> Option<i32> {
    unseenarr_core::library::folder_season_number(name)
}

/// Every non-sample video file of a completed download, sorted by path.
/// A pack has many files, often in sub-folders.
pub fn find_source_videos(content: &Path) -> Result<Vec<PathBuf>, ImportError> {
    let metadata = source_metadata(content)?;
    if metadata.is_file() {
        let name = content.file_name().unwrap_or_default().to_string_lossy();
        if is_movie_video(&name) && !is_sample(&name) {
            return Ok(vec![content.to_path_buf()]);
        }
        return Err(ImportError::Invalid(format!(
            "{} is not an episode video file",
            content.display()
        )));
    }
    if !metadata.is_dir() {
        return Err(ImportError::Invalid(format!(
            "{} is neither a file nor a directory",
            content.display()
        )));
    }
    let mut found = Vec::new();
    walk_all_videos(content, &mut found)?;
    found.sort();
    if found.is_empty() {
        return Err(ImportError::NoVideo(format!(
            "{} holds no episode video file",
            content.display()
        )));
    }
    Ok(found)
}

fn walk_all_videos(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), ImportError> {
    for entry in std::fs::read_dir(dir).map_err(|error| {
        ImportError::Io(io::Error::new(
            error.kind(),
            format!("{}: {error}", dir.display()),
        ))
    })? {
        let entry = entry.map_err(ImportError::Io)?;
        let file_type = entry.file_type().map_err(ImportError::Io)?;
        let name = entry.file_name().to_string_lossy().to_string();
        if is_temp_file_name(&name) {
            continue;
        }
        if file_type.is_dir() {
            if !is_extras_folder(&name) {
                walk_all_videos(&entry.path(), found)?;
            }
            continue;
        }
        if file_type.is_file() && is_movie_video(&name) && !is_sample(&name) {
            found.push(entry.path());
        }
    }
    Ok(())
}

struct TvPlaced {
    file_id: i32,
    target: PathBuf,
    hardlinked: bool,
    already: bool,
    deleted_files: Vec<DeletedFile>,
    /// A replaced file stayed on disk, so it is not in `deleted_files`.
    kept_old: bool,
    /// Discard warnings for the files this file replaced.
    warnings: Vec<String>,
}

struct TvPrepared {
    source: PathBuf,
    ids: Vec<i32>,
    release_group: Option<String>,
    file_name: String,
    relative: String,
    season_folder: String,
    season_dir: PathBuf,
    target: PathBuf,
    old_file_id: Option<i32>,
}

/// Replaces the same-name episode file of `profile_id` with `source`.
/// The plan has already been stored on the download row. The old target is
/// copied into the recycle bin before the new file is renamed over it, the
/// new sidecars replace collisions with old sidecars, and the database row
/// changes only after the new file and sidecars are in place.
struct TvUpgrade<'a> {
    download: &'a downloads::Model,
    show_id: i32,
    profile_id: i32,
    show_dir: &'a Path,
    source: &'a Path,
    target: &'a Path,
    relative: &'a str,
    old: &'a db::entities::episode_files::Model,
    ids: &'a [i32],
    release_group: Option<&'a str>,
    content: &'a str,
    move_source: bool,
    original_links: &'a HashMap<i32, Vec<i32>>,
    expected_source: Option<&'a SourceIdentity>,
}

async fn import_tv_upgrade(
    context: &Context<'_>,
    upgrade: TvUpgrade<'_>,
) -> Result<
    (
        db::entities::episode_files::Model,
        Placement,
        ReplacedEpisodes,
        Vec<PathBuf>,
    ),
    ImportError,
> {
    let TvUpgrade {
        download,
        show_id,
        profile_id,
        show_dir,
        source,
        target,
        relative,
        old,
        ids,
        release_group,
        content,
        move_source,
        original_links,
        expected_source,
    } = upgrade;
    verify_source_off_thread(source, expected_source).await?;
    let old_subtitles = prepare_old_subtitles(
        context,
        show_dir,
        target,
        crate::subtitles::VideoFile {
            target: db::subtitles::Target::EpisodeFile(old.id),
            relative_path: &old.relative_path,
            added_at: &old.added_at,
        },
        crate::subtitles::HistoryOwner::Show(old.show_id),
    )
    .await?;
    let sidecar_source = source.to_path_buf();
    let sidecar_target = target.to_path_buf();
    let extensions = context.extra_file_extensions.clone();
    let sidecar_pairs = tokio::task::spawn_blocking(move || {
        upgrade_sidecar_pairs(&sidecar_source, &sidecar_target, &extensions)
    })
    .await
    .map_err(join_failed)??;
    let inspection = inspect_source_off_thread(source, target).await?;
    let source_available = inspection.source_available;
    let size = inspection.size;
    let target_already = !source_available || inspection.same_entry || inspection.same_placement;
    let placement = if target_already {
        if move_source && source_available && !inspection.same_entry {
            remove_moved_source(source, target).await?;
            Placement {
                hardlinked: false,
                cross_device: true,
            }
        } else {
            Placement {
                hardlinked: inspection.hardlinked,
                cross_device: false,
            }
        }
    } else {
        let cleanup_dir = target.parent().unwrap_or(show_dir).to_path_buf();
        tokio::task::spawn_blocking(move || cleanup_stale_temp_files(&cleanup_dir))
            .await
            .map_err(join_failed)?;
        let source_for_swap = source.to_path_buf();
        let target_for_swap = target.to_path_buf();
        let relative_for_swap = relative.to_owned();
        let bin_for_swap = context.recycle_bin.clone();
        let use_hardlinks = context.use_hardlinks;
        let skip_free_space = context.skip_free_space;
        let expected_for_swap = expected_source.cloned();
        tokio::task::spawn_blocking(move || {
            replace_video_file(
                &source_for_swap,
                &target_for_swap,
                &relative_for_swap,
                bin_for_swap.as_deref(),
                use_hardlinks,
                skip_free_space,
                move_source,
                expected_for_swap.as_ref(),
            )
        })
        .await
        .map_err(join_failed)??
    };

    let (old_subtitles, placed_sidecars, skipped_sidecars) = place_upgrade_sidecars(
        context,
        sidecar_pairs,
        old_subtitles,
        relative.to_owned(),
        target.to_path_buf(),
    )
    .await?;
    swap_failpoint("discard", target)?;
    let mut warnings = Vec::new();
    if let Err(error) = old_subtitles.execute().await {
        tracing::warn!(path = %target.display(), %error, "could not remove the replaced file's subtitles");
        warnings.push(subtitle_removal_warning(&old.relative_path, error));
    }
    swap_failpoint("db", target)?;

    let file = db::shows::replace_episode_file(
        context.db,
        old.id,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: relative.to_owned(),
            size: i64::try_from(size).unwrap_or(i64::MAX),
            quality_id: download.quality_id,
            release_group: release_group.map(str::to_owned),
            scene_name: Some(download.release_title.clone()),
            indexer_flags: download_indexer_flags(download),
            episode_ids: ids.to_vec(),
        },
    )
    .await
    .map_err(show_failed)?;
    let video_name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let season_folder = relative
        .rsplit_once('/')
        .map_or("", |(folder, _)| folder)
        .to_owned();
    record_placed_sidecars(
        context.db,
        db::subtitles::Target::EpisodeFile(file.id),
        &video_name,
        &placed_sidecars,
        &season_folder,
    )
    .await;
    let replaced = replace_covered_episodes(
        context,
        show_dir,
        &file,
        ids,
        &placed_sidecars,
        original_links,
    )
    .await?;
    let mut deleted_files = vec![DeletedFile::of_episode(old)];
    deleted_files.extend(replaced.deleted_files);
    warnings.extend(replaced.warnings);
    let mut history = serde_json::json!({
        "downloadId": download.id,
        "clientDownloadId": download.client_download_id,
        "sourcePath": content,
        "relativePath": relative,
        "fileId": file.id,
        "episodeIds": ids,
        "qualityId": download.quality_id,
        "size": size,
        "hardlink": placement.hardlinked,
        "sidecars": placed_sidecars
            .iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy())
            .collect::<Vec<_>>(),
    });
    if !warnings.is_empty() {
        history["skipped"] = serde_json::json!(&warnings);
        history["message"] = serde_json::json!(warnings.join("; "));
    }
    if let Err(error) = db::history::record_imported_show(
        context.db,
        Some(show_id),
        ids.first().copied(),
        history.to_string(),
    )
    .await
    {
        tracing::warn!(%error, file = file.id, "could not record the episode import");
    }
    Ok((
        file,
        placement,
        ReplacedEpisodes {
            deleted_files,
            warnings,
            kept_old: replaced.kept_old,
        },
        skipped_sidecars,
    ))
}

/// Imports one show download: every video file lands in its season folder
/// under the Sonarr default episode name, linked to the episodes it covers
/// (docs/09-filesystem.md, "Import of an episode or a season pack"). A file
/// for episodes outside `download_episodes` is skipped with a reason; a
/// file that cannot be placed fails the import, and a retry imports only
/// the files not in the library yet.
pub(crate) async fn import_tv_with(
    context: &Context<'_>,
    download_id: i32,
) -> Result<TvOutcome, ImportError> {
    let download = db::downloads::find(context.db, download_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| ImportError::NotFound(format!("download {download_id} does not exist")))?;
    let stored_plan = ImportPlan::of(&download);
    let client = match download.download_client_id {
        Some(id) => db::download_clients::find(context.db, id)
            .await
            .map_err(failed)?,
        None => None,
    };
    let content_path = download
        .content_path
        .as_deref()
        .ok_or_else(|| ImportError::Invalid("the download has no content path".to_owned()))?;
    let content = crate::import_sources::local_path(
        client
            .as_ref()
            .and_then(|client| client.model.remote_path.as_deref()),
        client
            .as_ref()
            .and_then(|client| client.model.local_path.as_deref()),
        content_path,
    );
    let move_source = client
        .as_ref()
        .is_some_and(|client| client.model.kind == "sabnzbd");
    let manual = stored_plan.manual.clone();
    import_tv_plan(context, &download, true, content, move_source, &manual).await
}

/// Imports one show file chosen by hand from a server folder. The source is
/// left in place; the normal hardlink-or-copy placement applies.
/// Imports one show file chosen by hand while the caller holds the show
/// title lock.
pub(crate) async fn import_manual_tv(
    context: &Context<'_>,
    download: &downloads::Model,
    mappings: &[TvManualMapping],
    expected_source: &SourceIdentity,
) -> Result<TvOutcome, ImportError> {
    let content = download
        .content_path
        .clone()
        .ok_or_else(|| ImportError::Invalid("the manual import has no source path".to_owned()))?;
    import_tv_plan_locked(
        context,
        download,
        false,
        content,
        false,
        mappings,
        Some(expected_source),
    )
    .await
}

async fn import_tv_plan(
    context: &Context<'_>,
    download: &downloads::Model,
    persist_plan: bool,
    content: String,
    move_source: bool,
    manual_mappings: &[TvManualMapping],
) -> Result<TvOutcome, ImportError> {
    if let Some(show_id) = download.show_id {
        let _title_guard = context
            .locks
            .acquire(&crate::grab::show_title_lock_key(show_id))
            .await;
        return import_tv_plan_locked(
            context,
            download,
            persist_plan,
            content,
            move_source,
            manual_mappings,
            None,
        )
        .await;
    }
    import_tv_plan_locked(
        context,
        download,
        persist_plan,
        content,
        move_source,
        manual_mappings,
        None,
    )
    .await
}

async fn import_tv_plan_locked(
    context: &Context<'_>,
    download: &downloads::Model,
    persist_plan: bool,
    content: String,
    move_source: bool,
    manual_mappings: &[TvManualMapping],
    expected_source: Option<&SourceIdentity>,
) -> Result<TvOutcome, ImportError> {
    let show_id = download
        .show_id
        .ok_or_else(|| ImportError::Invalid("the download is not a show download".to_owned()))?;
    let profile_id = download
        .show_profile_id
        .ok_or_else(|| ImportError::Invalid("the download has no show profile".to_owned()))?;
    let stored_plan = ImportPlan::of(download);
    let show = db::shows::find(context.db, show_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| ImportError::NotFound(format!("show {show_id} does not exist")))?;
    let target_episodes = if manual_mappings.is_empty() {
        db::shows::episodes_of_download(context.db, download.id)
            .await
            .map_err(failed)?
    } else {
        let mut ids: Vec<i32> = Vec::new();
        for mapping in manual_mappings {
            for id in &mapping.episode_ids {
                if !ids.contains(id) {
                    ids.push(*id);
                }
            }
        }
        db::shows::episodes_by_ids(context.db, &ids)
            .await
            .map_err(failed)?
            .into_iter()
            .filter(|episode| episode.show_id == show_id)
            .collect()
    };
    if target_episodes.is_empty() {
        return Err(ImportError::Invalid(
            "no match: the download lists no episodes".to_owned(),
        ));
    }
    let target_ids: std::collections::HashSet<i32> =
        target_episodes.iter().map(|episode| episode.id).collect();
    let root = db::root_folders::find(context.db, show.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| {
            ImportError::NotFound(format!(
                "root folder {} does not exist",
                show.root_folder_id
            ))
        })?;
    let show_dir = library_dir(&root.path, &show.folder_name)?;
    let scan = content.clone();
    let scanned = tokio::task::spawn_blocking(move || find_source_videos(Path::new(&scan)))
        .await
        .map_err(join_failed)?;
    let mut source_error = None;
    let videos = match scanned {
        Ok(videos) => videos,
        Err(error) => {
            if !error.source_gone_after_move() {
                return Err(error);
            }
            // A Usenet import moves its files out of the download folder.
            // The plan covers targets written before the move; the retry
            // also looks in the library for a file moved without a row.
            source_error = Some(error);
            Vec::new()
        }
    };

    let all_episodes = db::shows::episodes_of(context.db, show_id)
        .await
        .map_err(failed)?;
    let show_aliases = db::shows::unambiguous_aliases_of(context.db, show_id)
        .await
        .map_err(failed)?;
    let alias_refs: Vec<&str> = show_aliases.iter().map(String::as_str).collect();
    let tv_episodes: Vec<unseenarr_core::scoring::TvEpisode<'_>> = all_episodes
        .iter()
        .map(|episode| unseenarr_core::scoring::TvEpisode {
            id: episode.id,
            season: episode.season_number,
            episode: episode.episode_number,
            absolute: episode.absolute_number,
            air_date: episode.air_date.as_deref(),
            air_date_utc: episode.air_date_utc.as_deref(),
            runtime_minutes: episode
                .runtime
                .and_then(|minutes| u32::try_from(minutes).ok()),
            monitored: episode.monitored,
        })
        .collect();
    let by_id: std::collections::HashMap<i32, &db::entities::episodes::Model> = all_episodes
        .iter()
        .map(|episode| (episode.id, episode))
        .collect();

    let quality_title =
        Quality::from_id(download.quality_id).map(|quality| quality.name().to_owned());
    let download_parsed = unseenarr_core::tv_release::parse(&download.release_title);
    let single_episode_download = target_episodes.len() == 1;
    let known_files = db::shows::files_of(context.db, show_id)
        .await
        .map_err(failed)?;
    let known_links = db::shows::file_links_of(context.db, &[show_id])
        .await
        .map_err(failed)?;
    let mut original_links: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in &known_links {
        original_links
            .entry(link.episode_file_id)
            .or_default()
            .push(link.episode_id);
    }

    let mut placed: Vec<TvPlaced> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut history_warnings: Vec<String> = Vec::new();
    let mut all_warnings: Vec<String> = Vec::new();
    let mut skipped_sidecars: Vec<PathBuf> = Vec::new();
    let mut first_error: Option<ImportError> = None;
    let mut prepared: Vec<TvPrepared> = Vec::new();

    let mapping_lookup: Vec<Option<usize>> = if manual_mappings.is_empty() {
        vec![None; videos.len()]
    } else {
        let scan_videos = videos.clone();
        let mappings = manual_mappings.to_vec();
        tokio::task::spawn_blocking(move || {
            use std::collections::HashMap as Map;
            let mut by_canonical: Map<PathBuf, usize> = Map::new();
            let mut by_name: Map<String, usize> = Map::new();
            for (index, mapping) in mappings.iter().enumerate() {
                let stored = Path::new(&mapping.source);
                by_name.insert(stored.to_string_lossy().to_lowercase(), index);
                if let Ok(canonical) = std::fs::canonicalize(stored) {
                    by_canonical.insert(canonical, index);
                }
            }
            scan_videos
                .iter()
                .map(|source| {
                    if let Ok(canonical) = std::fs::canonicalize(source)
                        && let Some(&index) = by_canonical.get(&canonical)
                    {
                        return Some(index);
                    }
                    by_name
                        .get(&source.to_string_lossy().to_lowercase())
                        .copied()
                })
                .collect()
        })
        .await
        .map_err(join_failed)?
    };

    for (video_index, source) in videos.iter().enumerate() {
        verify_source_off_thread(source, expected_source).await?;
        let source_name = source
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let season_folder = source
            .parent()
            .map(|parent| {
                parent
                    .file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().to_string())
            })
            .and_then(|name| folder_season(&name));
        let parsed = unseenarr_core::tv_release::parse_episode_file(
            &source_name,
            season_folder,
            Some(&show.title),
        );
        let parsed = unseenarr_core::tv_release::resolve_title_season(
            &parsed,
            &show.title,
            show.original_title.as_deref(),
            &alias_refs,
        )
        .unwrap_or(parsed);
        let ids = if manual_mappings.is_empty() {
            let mut ids = unseenarr_core::scoring::matched_episode_ids(&parsed, &tv_episodes);
            if ids.is_empty()
                && parsed.seasons.is_empty()
                && !parsed.episodes.is_empty()
                && let Some(season) = season_folder
            {
                ids = all_episodes
                    .iter()
                    .filter(|episode| {
                        episode.season_number == season
                            && parsed.episodes.contains(&(episode.episode_number as u16))
                    })
                    .map(|episode| episode.id)
                    .collect();
            }
            ids
        } else if let Some(mapping) =
            mapping_lookup[video_index].and_then(|index| manual_mappings.get(index))
        {
            mapping.episode_ids.clone()
        } else {
            skipped.push(format!("{source_name}: not selected for import"));
            continue;
        };
        if ids.is_empty() {
            skipped.push(format!("{source_name}: no episode matched"));
            continue;
        }
        if !ids.iter().all(|id| target_ids.contains(id)) {
            skipped.push(format!(
                "{source_name}: its episodes are not in this download"
            ));
            continue;
        }
        let rows: Vec<&db::entities::episodes::Model> =
            ids.iter().filter_map(|id| by_id.get(id).copied()).collect();
        let first_season = rows.first().map_or(0, |episode| episode.season_number);
        let version =
            if single_episode_download && parsed.version <= 1 && download_parsed.version > 1 {
                download_parsed.version
            } else {
                parsed.version
            };
        let facts = unseenarr_core::naming::EpisodeFacts {
            series_title: show.title.clone(),
            series_type: show.series_type.clone(),
            episodes: rows
                .iter()
                .map(|episode| (episode.season_number, episode.episode_number))
                .collect(),
            episode_titles: rows.iter().map(|episode| episode.title.clone()).collect(),
            air_date: rows
                .first()
                .and_then(|episode| episode.air_date.clone())
                .or_else(|| parsed.air_date.clone()),
            quality_title: quality_title.clone(),
            series_year: show.year,
            imdb_id: show.imdb_id.clone(),
            tvdb_id: show.tvdb_id.unwrap_or(0),
            tmdb_id: show.tmdb_id.unwrap_or(0),
            absolute_numbers: rows.iter().map(|episode| episode.absolute_number).collect(),
            file: FileFacts {
                quality: Quality::from_id(download.quality_id).map(|quality| QualityFacts {
                    title: quality.name().to_owned(),
                    version,
                }),
                release_group: parsed.release_group.clone(),
                scene_name: Some(download.release_title.clone()),
                original_file_name: source
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().to_string()),
                ..FileFacts::default()
            },
        };
        // With `rename_episodes` off (the default) the file keeps its
        // cleaned original name, as a movie file does.
        let stem = if context.naming.rename_episodes {
            unseenarr_core::naming::episode_file_name(&context.naming, &facts)
        } else {
            let kept = source
                .file_stem()
                .map(|stem| context.naming.original_file_name(&stem.to_string_lossy()))
                .unwrap_or_default();
            if kept.is_empty() {
                unseenarr_core::naming::episode_file_name(&context.naming, &facts)
            } else {
                kept
            }
        };
        let extension = source
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_else(|| "mkv".to_owned());
        let file_name = if stem
            .to_ascii_lowercase()
            .ends_with(&format!(".{extension}"))
        {
            stem
        } else {
            format!("{stem}.{extension}")
        };
        let season_folder =
            context
                .naming
                .season_folder(&facts.series_facts(), show.season_folder, first_season);
        let relative = if season_folder.is_empty() {
            file_name.clone()
        } else {
            format!("{season_folder}/{file_name}")
        };
        let season_dir = if season_folder.is_empty() {
            show_dir.clone()
        } else {
            show_dir.join(&season_folder)
        };
        let mut target = season_dir.join(&file_name);
        let mut relative = relative;
        let mut file_name = file_name;
        let mut season_folder = season_folder;
        let mut season_dir = season_dir;
        let mut old_file_id = None;
        if let Some(existing) = known_files
            .iter()
            .find(|file| same_name(&file.relative_path, &relative))
        {
            relative = existing.relative_path.clone();
            target = show_dir.join(&relative);
            file_name = target
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            season_folder = relative
                .rsplit_once('/')
                .map_or("", |(folder, _)| folder)
                .to_owned();
            season_dir = target.parent().unwrap_or(&show_dir).to_path_buf();
            if existing.show_profile_id == Some(profile_id) && target.exists() {
                let linked_ids: std::collections::HashSet<i32> = known_links
                    .iter()
                    .filter(|link| link.episode_file_id == existing.id)
                    .map(|link| link.episode_id)
                    .collect();
                if linked_ids == ids.iter().copied().collect() {
                    let pending_old_id = stored_plan
                        .files
                        .iter()
                        .find(|entry| {
                            entry.source == source.to_string_lossy()
                                || same_name(&entry.relative_path, &relative)
                        })
                        .and_then(|entry| entry.old_file_id);
                    if !same_placement_off_thread(source, &target).await
                        || pending_old_id == Some(existing.id)
                    {
                        old_file_id = Some(existing.id);
                    }
                }
            }
        }
        prepared.push(TvPrepared {
            source: source.clone(),
            ids,
            release_group: parsed.release_group.clone(),
            file_name,
            relative,
            season_folder,
            season_dir,
            target,
            old_file_id,
        });
    }

    // The plan is written before any file moves, so a retry can finish a
    // record whose move completed without its row (issue #556). Entries of
    // an earlier attempt whose source is gone stay in the plan.
    let present: std::collections::HashSet<String> = videos
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();
    let mut plan_files: Vec<PlannedFile> = prepared
        .iter()
        .map(|item| PlannedFile {
            source: item.source.to_string_lossy().to_string(),
            relative_path: item.relative.clone(),
            episode_ids: item.ids.clone(),
            release_group: item.release_group.clone(),
            scene_name: Some(download.release_title.clone()),
            old_file_id: item.old_file_id,
        })
        .collect();
    for entry in &stored_plan.files {
        if !present.contains(&entry.source)
            && !plan_files.iter().any(|kept| kept.source == entry.source)
        {
            plan_files.push(entry.clone());
        }
    }
    let mut plan = ImportPlan {
        files: plan_files,
        manual: stored_plan.manual.clone(),
    };
    if persist_plan && !plan.files.is_empty() {
        save_import_plan(context.db, download.id, &plan).await?;
    }
    let recovered: Vec<PlannedFile> = if persist_plan {
        plan.files
            .iter()
            .filter(|entry| {
                !prepared
                    .iter()
                    .any(|item| item.source.to_string_lossy() == entry.source)
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let mut not_moved: std::collections::HashSet<String> = std::collections::HashSet::new();

    for item in &prepared {
        let source = item.source.clone();
        let ids = item.ids.clone();
        let mut file_name = item.file_name.clone();
        let mut relative = item.relative.clone();
        let mut season_folder = item.season_folder.clone();
        let mut season_dir = item.season_dir.clone();
        let mut target = item.target.clone();

        // A file already recorded for this path is the retry case, unless
        // the source is a different file and replaces it as an upgrade.
        let known = db::shows::files_of(context.db, show_id)
            .await
            .map_err(failed)?;
        if let Some(existing) = known
            .iter()
            .find(|file| same_name(&file.relative_path, &relative))
        {
            relative = existing.relative_path.clone();
            target = show_dir.join(&relative);
            file_name = target
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            season_folder = relative
                .rsplit_once('/')
                .map_or("", |(folder, _)| folder)
                .to_owned();
            season_dir = target.parent().unwrap_or(&show_dir).to_path_buf();
            if existing.show_profile_id.is_some() && existing.show_profile_id != Some(profile_id) {
                if first_error.is_none() {
                    first_error = Some(ImportError::Invalid(format!(
                        "the target {} already belongs to another profile of this show",
                        target.display()
                    )));
                }
                not_moved.insert(source.to_string_lossy().to_string());
                continue;
            }
            let linked = db::shows::episodes_of_file(context.db, existing.id)
                .await
                .map_err(failed)?;
            let linked_ids: std::collections::HashSet<i32> =
                linked.iter().map(|episode| episode.id).collect();
            if linked_ids == ids.iter().copied().collect() && target.exists() {
                if existing.show_profile_id.is_none() {
                    if !same_placement_off_thread(&source, &target).await {
                        if first_error.is_none() {
                            first_error = Some(ImportError::Invalid(format!(
                                "the target {} already exists",
                                target.display()
                            )));
                        }
                        not_moved.insert(source.to_string_lossy().to_string());
                        continue;
                    }
                    let size = std::fs::metadata(&target)
                        .map(|meta| meta.len())
                        .unwrap_or(existing.size.max(0) as u64);
                    let indexer_flags = download_indexer_flags(download);
                    let claimed = match db::shows::claim_episode_file_with_flags(
                        context.db,
                        db::shows::ClaimEpisodeFile {
                            file_id: existing.id,
                            show_profile_id: profile_id,
                            size: i64::try_from(size).unwrap_or(i64::MAX),
                            quality_id: download.quality_id,
                            release_group: item.release_group.as_deref(),
                            scene_name: Some(download.release_title.as_str()),
                            indexer_flags: indexer_flags.as_deref(),
                        },
                    )
                    .await
                    {
                        Ok(file) => file,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(show_failed(error));
                            }
                            not_moved.insert(source.to_string_lossy().to_string());
                            continue;
                        }
                    };
                    let ReplacedEpisodes {
                        deleted_files,
                        warnings: file_warnings,
                        kept_old,
                    } = match replace_covered_episodes(
                        context,
                        &show_dir,
                        &claimed,
                        &ids,
                        &[],
                        &original_links,
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                            continue;
                        }
                    };
                    all_warnings.extend(file_warnings.iter().cloned());
                    history_warnings.extend(file_warnings.iter().cloned());
                    let hardlinked = is_hardlink_off_thread(&source, &target).await;
                    placed.push(TvPlaced {
                        file_id: existing.id,
                        target,
                        hardlinked,
                        already: true,
                        deleted_files,
                        kept_old,
                        warnings: file_warnings,
                    });
                    continue;
                }
                let stored_old_id = stored_plan
                    .files
                    .iter()
                    .find(|entry| {
                        entry.source == source.to_string_lossy()
                            || same_name(&entry.relative_path, &relative)
                    })
                    .and_then(|entry| entry.old_file_id);
                let pending_upgrade = stored_old_id == Some(existing.id);
                if same_placement_off_thread(&source, &target).await && !pending_upgrade {
                    let ReplacedEpisodes {
                        deleted_files,
                        warnings: file_warnings,
                        kept_old,
                    } = match replace_covered_episodes(
                        context,
                        &show_dir,
                        existing,
                        &ids,
                        &[],
                        &original_links,
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                            continue;
                        }
                    };
                    all_warnings.extend(file_warnings.iter().cloned());
                    history_warnings.extend(file_warnings.iter().cloned());
                    let hardlinked = is_hardlink_off_thread(&source, &target).await;
                    placed.push(TvPlaced {
                        file_id: existing.id,
                        target,
                        hardlinked,
                        already: true,
                        deleted_files,
                        kept_old,
                        warnings: file_warnings,
                    });
                    continue;
                }
                match import_tv_upgrade(
                    context,
                    TvUpgrade {
                        download,
                        show_id,
                        profile_id,
                        show_dir: &show_dir,
                        source: &source,
                        target: &target,
                        relative: &relative,
                        old: existing,
                        ids: &ids,
                        release_group: item.release_group.as_deref(),
                        content: &content,
                        move_source,
                        original_links: &original_links,
                        expected_source,
                    },
                )
                .await
                {
                    Ok((file, placement, replaced, file_skipped_sidecars)) => {
                        skipped_sidecars.extend(file_skipped_sidecars);
                        original_links.insert(file.id, ids.clone());
                        let ReplacedEpisodes {
                            deleted_files,
                            warnings: file_warnings,
                            kept_old,
                        } = replaced;
                        all_warnings.extend(file_warnings.iter().cloned());
                        placed.push(TvPlaced {
                            file_id: file.id,
                            target,
                            hardlinked: placement.hardlinked,
                            already: false,
                            deleted_files,
                            kept_old,
                            warnings: file_warnings,
                        });
                    }
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
                continue;
            }
            if first_error.is_none() {
                first_error = Some(ImportError::Invalid(format!(
                    "the target {} already exists for other episodes",
                    target.display()
                )));
            }
            not_moved.insert(source.to_string_lossy().to_string());
            continue;
        }

        let source_for_placement = source.clone();
        let target_for_placement = target.clone();
        let season_dir_for_placement = season_dir.clone();
        let use_hardlinks = context.use_hardlinks;
        let skip_free_space = context.skip_free_space;
        let expected_for_placement = expected_source.cloned();
        let placement = tokio::task::spawn_blocking(move || {
            let target = target_for_placement.clone();
            cleanup_stale_temp_files(&season_dir_for_placement);
            check_path(&target)?;
            let size = std::fs::metadata(&source_for_placement)
                .map_err(|error| {
                    ImportError::Io(io::Error::new(
                        error.kind(),
                        format!("{}: {error}", source_for_placement.display()),
                    ))
                })?
                .len();
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    ImportError::Io(io::Error::new(
                        error.kind(),
                        format!("{}: {error}", parent.display()),
                    ))
                })?;
            }
            // Same placement retry: an earlier attempt placed the file but
            // its database write did not finish.
            if target.exists() {
                if !same_placement(&source_for_placement, &target) {
                    return Err(ImportError::Invalid(format!(
                        "the target {} already exists",
                        target.display()
                    )));
                }
                let hardlinked = is_hardlink(&source_for_placement, &target);
                return Ok((
                    target,
                    Placement {
                        hardlinked,
                        cross_device: false,
                    },
                    size,
                ));
            }
            let placement = place_checked(
                &source_for_placement,
                &target,
                &season_dir_for_placement,
                size,
                use_hardlinks,
                skip_free_space,
                move_source,
                expected_for_placement.as_ref(),
            )?;
            Ok((target_for_placement, placement, size))
        })
        .await
        .map_err(join_failed);
        let (target, placement, size) = match placement {
            Ok(Ok(placed_file)) => placed_file,
            Ok(Err(error)) => {
                not_moved.insert(source.to_string_lossy().to_string());
                if first_error.is_none() {
                    // Collision and path problems name their reason; keep the
                    // first failure and carry on with the other files so a
                    // retry finds them in place.
                    tracing::warn!(file = %source.display(), %error, "episode file import failed");
                    first_error = Some(error);
                }
                continue;
            }
            Err(error) => {
                if !source_gone(&source) {
                    not_moved.insert(source.to_string_lossy().to_string());
                }
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };

        let sidecar_source = source.clone();
        let sidecar_target = target.clone();
        let extensions = context.extra_file_extensions.clone();
        let sidecars = tokio::task::spawn_blocking(move || {
            import_sidecars(&sidecar_source, &sidecar_target, &extensions, use_hardlinks)
        })
        .await
        .map_err(join_failed);
        let (placed_sidecars, file_skipped_sidecars) = match sidecars {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };

        skipped_sidecars.extend(file_skipped_sidecars);
        let file = match db::shows::create_episode_file(
            context.db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: relative.clone(),
                size: i64::try_from(size).unwrap_or(i64::MAX),
                quality_id: download.quality_id,
                release_group: item.release_group.clone(),
                scene_name: Some(download.release_title.clone()),
                indexer_flags: download_indexer_flags(download),
                episode_ids: ids.clone(),
            },
        )
        .await
        {
            Ok(file) => file,
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(failed(error));
                }
                continue;
            }
        };

        record_placed_sidecars(
            context.db,
            db::subtitles::Target::EpisodeFile(file.id),
            &file_name,
            &placed_sidecars,
            &season_folder,
        )
        .await;

        original_links.insert(file.id, ids.clone());
        let ReplacedEpisodes {
            deleted_files,
            warnings: file_warnings,
            kept_old,
        } = replace_covered_episodes(
            context,
            &show_dir,
            &file,
            &ids,
            &placed_sidecars,
            &original_links,
        )
        .await?;
        all_warnings.extend(file_warnings.iter().cloned());

        let mut history = serde_json::json!({
            "downloadId": download.id,
            "clientDownloadId": download.client_download_id,
            "sourcePath": content,
            "relativePath": relative,
            "fileId": file.id,
            "episodeIds": ids,
            "qualityId": download.quality_id,
            "size": size,
            "hardlink": placement.hardlinked,
            "sidecars": placed_sidecars
                .iter()
                .filter_map(|path| path.file_name())
                .map(|name| name.to_string_lossy())
                .collect::<Vec<_>>(),
        });
        if !file_warnings.is_empty() {
            history["skipped"] = serde_json::json!(&file_warnings);
            history["message"] = serde_json::json!(file_warnings.join("; "));
        }
        if let Err(error) = db::history::record_imported_show(
            context.db,
            Some(show_id),
            ids.first().copied(),
            history.to_string(),
        )
        .await
        {
            tracing::warn!(%error, file = file.id, "could not record the episode import");
        }
        placed.push(TvPlaced {
            file_id: file.id,
            target,
            hardlinked: placement.hardlinked,
            already: false,
            deleted_files,
            kept_old,
            warnings: file_warnings,
        });
    }

    // Files of an earlier attempt whose source was already moved out of the
    // download folder are recorded from the planned target when the row is
    // missing (issue #556).
    for entry in &recovered {
        if entry.episode_ids.is_empty() {
            if first_error.is_none() {
                first_error = Some(ImportError::Invalid(format!(
                    "the planned file {} lists no episodes",
                    entry.relative_path
                )));
            }
            continue;
        }
        let relative = entry.relative_path.clone();
        let Some(planned_target) = crate::movies::movie_file_path(&show_dir, &relative) else {
            if first_error.is_none() {
                first_error = Some(ImportError::Invalid(format!(
                    "unsafe file path {relative:?}"
                )));
            }
            continue;
        };
        let known = db::shows::files_of(context.db, show_id)
            .await
            .map_err(failed)?;
        let existing = known.iter().find(|file| {
            same_name(&file.relative_path, &relative)
                && crate::movies::movie_file_path(&show_dir, &file.relative_path).is_some()
        });
        let target = existing
            .and_then(|file| crate::movies::movie_file_path(&show_dir, &file.relative_path))
            .unwrap_or(planned_target);
        if !target.exists() {
            if first_error.is_none() {
                first_error = Some(ImportError::NotFound(format!(
                    "the planned file {} is missing",
                    target.display()
                )));
            }
            continue;
        }
        if let Some(existing) = existing {
            if existing.show_profile_id.is_some() && existing.show_profile_id != Some(profile_id) {
                if first_error.is_none() {
                    first_error = Some(ImportError::Invalid(format!(
                        "the target {} already belongs to another profile of this show",
                        target.display()
                    )));
                }
                continue;
            }
            let linked = db::shows::episodes_of_file(context.db, existing.id)
                .await
                .map_err(failed)?;
            let linked_ids: std::collections::HashSet<i32> =
                linked.iter().map(|episode| episode.id).collect();
            let wanted: std::collections::HashSet<i32> =
                entry.episode_ids.iter().copied().collect();
            if linked_ids == wanted {
                if existing.show_profile_id.is_none() {
                    let size = std::fs::metadata(&target)
                        .map(|meta| meta.len())
                        .unwrap_or(existing.size.max(0) as u64);
                    let scene_name = entry
                        .scene_name
                        .clone()
                        .or_else(|| Some(download.release_title.clone()));
                    let indexer_flags = download_indexer_flags(download);
                    let claimed = match db::shows::claim_episode_file_with_flags(
                        context.db,
                        db::shows::ClaimEpisodeFile {
                            file_id: existing.id,
                            show_profile_id: profile_id,
                            size: i64::try_from(size).unwrap_or(i64::MAX),
                            quality_id: download.quality_id,
                            release_group: entry.release_group.as_deref(),
                            scene_name: scene_name.as_deref(),
                            indexer_flags: indexer_flags.as_deref(),
                        },
                    )
                    .await
                    {
                        Ok(file) => file,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(show_failed(error));
                            }
                            continue;
                        }
                    };
                    let ReplacedEpisodes {
                        deleted_files,
                        warnings: file_warnings,
                        kept_old,
                    } = match replace_covered_episodes(
                        context,
                        &show_dir,
                        &claimed,
                        &entry.episode_ids,
                        &[],
                        &original_links,
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                            continue;
                        }
                    };
                    all_warnings.extend(file_warnings.iter().cloned());
                    history_warnings.extend(file_warnings.iter().cloned());
                    placed.push(TvPlaced {
                        file_id: existing.id,
                        target,
                        hardlinked: false,
                        already: true,
                        deleted_files,
                        kept_old,
                        warnings: file_warnings,
                    });
                    continue;
                }
                if entry.old_file_id == Some(existing.id) {
                    let source = PathBuf::from(&entry.source);
                    match import_tv_upgrade(
                        context,
                        TvUpgrade {
                            download,
                            show_id,
                            profile_id,
                            show_dir: &show_dir,
                            source: &source,
                            target: &target,
                            relative: &existing.relative_path,
                            old: existing,
                            ids: &entry.episode_ids,
                            release_group: entry.release_group.as_deref(),
                            content: &content,
                            move_source: false,
                            original_links: &original_links,
                            expected_source: None,
                        },
                    )
                    .await
                    {
                        Ok((file, placement, replaced, file_skipped_sidecars)) => {
                            skipped_sidecars.extend(file_skipped_sidecars);
                            original_links.insert(file.id, entry.episode_ids.clone());
                            let ReplacedEpisodes {
                                deleted_files,
                                warnings: file_warnings,
                                kept_old,
                            } = replaced;
                            all_warnings.extend(file_warnings.iter().cloned());
                            placed.push(TvPlaced {
                                file_id: file.id,
                                target,
                                hardlinked: placement.hardlinked,
                                already: false,
                                deleted_files,
                                kept_old,
                                warnings: file_warnings,
                            });
                        }
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                    continue;
                }
                let ReplacedEpisodes {
                    deleted_files,
                    warnings: file_warnings,
                    kept_old,
                } = match replace_covered_episodes(
                    context,
                    &show_dir,
                    existing,
                    &entry.episode_ids,
                    &[],
                    &original_links,
                )
                .await
                {
                    Ok(result) => result,
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                        continue;
                    }
                };
                all_warnings.extend(file_warnings.iter().cloned());
                history_warnings.extend(file_warnings.iter().cloned());
                placed.push(TvPlaced {
                    file_id: existing.id,
                    target,
                    hardlinked: false,
                    already: true,
                    deleted_files,
                    kept_old,
                    warnings: file_warnings,
                });
                continue;
            }
            if first_error.is_none() {
                first_error = Some(ImportError::Invalid(format!(
                    "the target {} already exists for other episodes",
                    target.display()
                )));
            }
            continue;
        }

        let sidecar_source = PathBuf::from(&entry.source);
        let sidecar_target = target.clone();
        let extensions = context.extra_file_extensions.clone();
        let use_hardlinks = context.use_hardlinks;
        let sidecars = tokio::task::spawn_blocking(move || {
            import_sidecars(&sidecar_source, &sidecar_target, &extensions, use_hardlinks)
        })
        .await
        .map_err(join_failed);
        let (placed_sidecars, file_skipped_sidecars) = match sidecars {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };
        skipped_sidecars.extend(file_skipped_sidecars);
        let size = std::fs::metadata(&target)
            .map(|meta| meta.len())
            .unwrap_or(0);
        let file = match db::shows::create_episode_file(
            context.db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: relative.clone(),
                size: i64::try_from(size).unwrap_or(i64::MAX),
                quality_id: download.quality_id,
                release_group: entry.release_group.clone(),
                scene_name: entry
                    .scene_name
                    .clone()
                    .or_else(|| Some(download.release_title.clone())),
                indexer_flags: download_indexer_flags(download),
                episode_ids: entry.episode_ids.clone(),
            },
        )
        .await
        {
            Ok(file) => file,
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(failed(error));
                }
                continue;
            }
        };
        let file_name = target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let season_folder = relative
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder)
            .to_owned();
        record_placed_sidecars(
            context.db,
            db::subtitles::Target::EpisodeFile(file.id),
            &file_name,
            &placed_sidecars,
            &season_folder,
        )
        .await;
        original_links.insert(file.id, entry.episode_ids.clone());
        let ReplacedEpisodes {
            deleted_files,
            warnings: file_warnings,
            kept_old,
        } = match replace_covered_episodes(
            context,
            &show_dir,
            &file,
            &entry.episode_ids,
            &placed_sidecars,
            &original_links,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };
        all_warnings.extend(file_warnings.iter().cloned());
        let mut history = serde_json::json!({
            "downloadId": download.id,
            "clientDownloadId": download.client_download_id,
            "sourcePath": content,
            "relativePath": relative,
            "fileId": file.id,
            "episodeIds": &entry.episode_ids,
            "qualityId": download.quality_id,
            "size": size,
            "hardlink": false,
            "sidecars": placed_sidecars
                .iter()
                .filter_map(|path| path.file_name())
                .map(|name| name.to_string_lossy())
                .collect::<Vec<_>>(),
        });
        if !file_warnings.is_empty() {
            history["skipped"] = serde_json::json!(&file_warnings);
            history["message"] = serde_json::json!(file_warnings.join("; "));
        }
        if let Err(error) = db::history::record_imported_show(
            context.db,
            Some(show_id),
            entry.episode_ids.first().copied(),
            history.to_string(),
        )
        .await
        {
            tracing::warn!(%error, file = file.id, "could not record the episode import");
        }
        placed.push(TvPlaced {
            file_id: file.id,
            target,
            hardlinked: false,
            already: false,
            deleted_files,
            kept_old,
            warnings: file_warnings,
        });
    }

    let mut download_skipped = skipped.clone();
    download_skipped.extend(history_warnings);
    if !download_skipped.is_empty() {
        let history = serde_json::json!({
            "downloadId": download.id,
            "clientDownloadId": download.client_download_id,
            "skipped": download_skipped,
            "message": download_skipped.join("; "),
        });
        if let Err(error) =
            db::history::record_imported_show(context.db, Some(show_id), None, history.to_string())
                .await
        {
            tracing::warn!(%error, download = download.id, "could not record skipped episode files");
        }
    }

    if let Some(error) = first_error {
        if !not_moved.is_empty() {
            plan.files
                .retain(|entry| !not_moved.contains(&entry.source));
            if persist_plan {
                if plan.files.is_empty() && plan.manual.is_empty() {
                    clear_import_plan(context.db, download.id).await?;
                } else {
                    save_import_plan(context.db, download.id, &plan).await?;
                }
            }
        }
        return Err(error);
    }
    if placed.is_empty() {
        // Every file left in a pack folder can be a skipped one (an episode
        // this download does not list) after a move import already placed
        // the rest. Recorded files for this download count as placed.
        if persist_plan {
            let wanted_ids: Vec<i32> = target_episodes.iter().map(|episode| episode.id).collect();
            if let Some(outcome) =
                already_imported_tv(context, download, show_id, &wanted_ids, &show_dir).await?
            {
                if persist_plan {
                    clear_import_plan(context.db, download.id).await?;
                }
                return Ok(outcome);
            }
        }
        if let Some(error) = source_error {
            return Err(error);
        }
        return Err(ImportError::Invalid(format!(
            "no match: no file in the download matched an episode of {} ({})",
            show.title,
            skipped.join("; ")
        )));
    }
    if persist_plan {
        clear_import_plan(context.db, download.id).await?;
    }
    let mut outcome_skipped = skipped;
    outcome_skipped.extend(all_warnings);
    Ok(TvOutcome {
        show_id,
        files: placed
            .iter()
            .map(|placed| TvFileOutcome {
                file_id: placed.file_id,
                deleted_files: placed.deleted_files.clone(),
                is_upgrade: placed.kept_old || !placed.deleted_files.is_empty(),
                warnings: placed.warnings.clone(),
            })
            .collect(),
        targets: placed.iter().map(|placed| placed.target.clone()).collect(),
        hardlinked: placed.iter().any(|placed| placed.hardlinked),
        already: placed.iter().all(|placed| placed.already),
        skipped: outcome_skipped,
        skipped_sidecars,
    })
}

struct ReplacedEpisodes {
    deleted_files: Vec<DeletedFile>,
    warnings: Vec<String>,
    kept_old: bool,
}

/// Warning for a replaced file that stays on disk.
fn removal_warning(relative: &str, error: impl fmt::Display) -> String {
    format!("{relative}: could not remove the replaced file: {error}")
}

/// Warning for a replaced file's subtitles that stay on disk.
fn subtitle_removal_warning(relative: &str, error: impl fmt::Display) -> String {
    format!("{relative}: could not remove the replaced file's subtitles: {error}")
}

/// Warning for a replaced file recorded outside its library folder.
fn kept_outside_warning(relative: &str, library: &str) -> String {
    format!("{relative}: kept a replaced file outside the {library} folder")
}

/// Upgrade: detach each covered episode from its previous file, and remove
/// a file that covers nothing any more. Returns the replaced files that were
/// removed from the library, warnings for files that stay on disk, and
/// whether any replaced file was kept.
async fn replace_covered_episodes(
    context: &Context<'_>,
    show_dir: &Path,
    file: &db::entities::episode_files::Model,
    ids: &[i32],
    placed_sidecars: &[PathBuf],
    original_links: &HashMap<i32, Vec<i32>>,
) -> Result<ReplacedEpisodes, ImportError> {
    let mut olds: Vec<db::entities::episode_files::Model> = Vec::new();
    for episode_id in ids {
        let covering = db::shows::files_of_episode(context.db, *episode_id)
            .await
            .map_err(failed)?;
        for old in covering {
            if old.id == file.id || old.show_profile_id != file.show_profile_id {
                // A file of another profile (or an unmanaged file) stays:
                // each profile holds its own file per episode.
                continue;
            }
            if !olds.iter().any(|existing| existing.id == old.id) {
                olds.push(old);
            }
        }
    }

    let covered: std::collections::HashSet<i32> = ids.iter().copied().collect();
    let keep: Vec<PathBuf> = std::iter::once(show_dir.join(&file.relative_path))
        .chain(placed_sidecars.iter().cloned())
        .collect();
    enum Removal {
        Kept,
        KeptUnmanaged {
            warning: String,
        },
        Removed {
            path: PathBuf,
            subtitles: crate::subtitles::SubtitleDiscard,
        },
    }

    let mut plans: Vec<(db::entities::episode_files::Model, Removal)> = Vec::new();
    for old in olds {
        let linked = db::shows::episodes_of_file(context.db, old.id)
            .await
            .map_err(failed)?;
        if linked.iter().any(|episode| !covered.contains(&episode.id)) {
            plans.push((old, Removal::Kept));
            continue;
        }
        // A file recorded outside the show folder stays unmanaged and is
        // never removed from disk.
        let Some(old_path) = crate::movies::movie_file_path(show_dir, &old.relative_path) else {
            tracing::warn!(file = old.id, path = %old.relative_path, "kept a replaced file outside the show folder");
            let warning = kept_outside_warning(&old.relative_path, "show");
            plans.push((old, Removal::KeptUnmanaged { warning }));
            continue;
        };
        let subtitles = match crate::subtitles::SubtitleDiscard::prepare(
            context.db,
            show_dir,
            crate::subtitles::VideoFile {
                target: db::subtitles::Target::EpisodeFile(old.id),
                relative_path: &old.relative_path,
                added_at: &old.added_at,
            },
            crate::subtitles::HistoryOwner::Show(old.show_id),
            &keep,
            crate::subtitles::DiscardTarget::Bin(context.recycle_bin.as_deref()),
        )
        .await
        {
            Ok(subtitles) => subtitles,
            Err(error) => {
                let warning = removal_warning(&old.relative_path, &error);
                tracing::warn!(file = old.id, path = %old.relative_path, %error, "could not prepare to remove the replaced file");
                plans.push((old, Removal::KeptUnmanaged { warning }));
                continue;
            }
        };
        plans.push((
            old,
            Removal::Removed {
                path: old_path,
                subtitles,
            },
        ));
    }

    let mut deleted_files = Vec::new();
    let mut warnings = Vec::new();
    let mut kept_old = false;
    for (old, removal) in plans {
        match removal {
            Removal::Kept => {
                db::shows::unlink_episodes(context.db, old.id, ids)
                    .await
                    .map_err(failed)?;
            }
            Removal::KeptUnmanaged { warning } => {
                warnings.push(warning);
                kept_old = true;
                let links = original_links.get(&old.id).map_or(&[][..], Vec::as_slice);
                keep_unmanaged(context.db, &old, links).await;
            }
            Removal::Removed { path, subtitles } => {
                let log_path = path.clone();
                let bin = context.recycle_bin.clone();
                let relative = old.relative_path.clone();
                let removed = tokio::task::spawn_blocking(move || {
                    crate::recycle_bin::discard_with(bin.as_deref(), &path, &relative)
                })
                .await;
                let failure = match removed {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(error) => Some(error.to_string()),
                };
                if let Some(error) = failure {
                    tracing::warn!(path = %log_path.display(), error, "could not remove the replaced file");
                    warnings.push(removal_warning(&old.relative_path, error));
                    kept_old = true;
                    let links = original_links.get(&old.id).map_or(&[][..], Vec::as_slice);
                    keep_unmanaged(context.db, &old, links).await;
                    continue;
                }
                deleted_files.push(DeletedFile::of_episode(&old));
                if let Err(error) = subtitles.execute().await {
                    tracing::warn!(file = old.id, path = %old.relative_path, %error, "could not remove the replaced file's subtitles");
                    warnings.push(subtitle_removal_warning(&old.relative_path, error));
                }
                if let Err(error) = db::shows::delete_episode_file(context.db, old.id).await {
                    tracing::warn!(file = old.id, %error, "could not forget the replaced file");
                }
            }
        }
    }
    Ok(ReplacedEpisodes {
        deleted_files,
        warnings,
        kept_old,
    })
}

async fn keep_unmanaged(
    db: &DatabaseConnection,
    old: &db::entities::episode_files::Model,
    original_ids: &[i32],
) {
    if let Err(error) = db::shows::unmanage_episode_file(db, old.id).await {
        tracing::warn!(file = old.id, %error, "could not keep the replaced file as unmanaged");
    }
    if let Err(error) = db::shows::link_episodes(db, old.id, original_ids).await {
        tracing::warn!(file = old.id, %error, "could not restore the replaced file's episode links");
    }
}

/// The outcome when an earlier attempt of this download already recorded
/// a file for every episode it covers and each file is still at its target
/// path. A recorded file counts only when it belongs to this download: its
/// scene name is the release title the import stored, and its show profile
/// is the download's. An upgrade's replaced files and adopted library
/// files do not match, so a rerun with its source gone still fails instead
/// of marking the download imported with somebody else's files.
async fn already_imported_tv(
    context: &Context<'_>,
    download: &downloads::Model,
    show_id: i32,
    episode_ids: &[i32],
    show_dir: &Path,
) -> Result<Option<TvOutcome>, ImportError> {
    if episode_ids.is_empty() {
        return Ok(None);
    }
    let mut files = Vec::new();
    let mut targets = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for episode_id in episode_ids {
        let covering = db::shows::files_of_episode(context.db, *episode_id)
            .await
            .map_err(failed)?;
        let found = covering.iter().find_map(|file| {
            if file.show_profile_id != download.show_profile_id
                || file.scene_name.as_deref() != Some(download.release_title.as_str())
            {
                return None;
            }
            let target = crate::movies::movie_file_path(show_dir, &file.relative_path)?;
            target.exists().then_some((file, target))
        });
        let Some((file, target)) = found else {
            return Ok(None);
        };
        if seen.insert(file.id) {
            files.push(TvFileOutcome {
                file_id: file.id,
                deleted_files: Vec::new(),
                is_upgrade: false,
                warnings: Vec::new(),
            });
            targets.push(target);
        }
    }
    if files.is_empty() {
        return Ok(None);
    }
    Ok(Some(TvOutcome {
        show_id,
        files,
        targets,
        hardlinked: false,
        already: true,
        skipped: Vec::new(),
        skipped_sidecars: Vec::new(),
    }))
}

/// The files next to a video named `<stem>.<anything>.<extension>` with an
/// extension of the list, as their path and the suffix from the end of the
/// stem onward (`.en.srt`). The folder is not searched recursively.
fn sidecars(
    dir: &Path,
    stem: &str,
    extensions: &[String],
) -> Result<Vec<(PathBuf, String)>, ImportError> {
    let mut found = Vec::new();
    if extensions.is_empty() {
        return Ok(found);
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(error) => {
            return Err(ImportError::Io(io::Error::new(
                error.kind(),
                format!("{}: {error}", dir.display()),
            )));
        }
    };
    for entry in entries {
        let entry = entry.map_err(ImportError::Io)?;
        if !entry.file_type().map_err(ImportError::Io)?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if is_temp_file_name(&name) {
            continue;
        }
        let Some(prefix) = name.get(..stem.len()) else {
            continue;
        };
        let suffix = &name[stem.len()..];
        if !prefix.eq_ignore_ascii_case(stem) || !suffix.starts_with('.') {
            continue;
        }
        let extension = suffix.rsplit('.').next().unwrap_or_default();
        if extensions
            .iter()
            .any(|wanted| wanted.eq_ignore_ascii_case(extension))
        {
            found.push((entry.path(), suffix.to_owned()));
        }
    }
    Ok(found)
}

/// Splits a stored relative path into its folder and file name parts.
fn split_relative(relative: &str) -> Option<(&str, &str)> {
    #[cfg(windows)]
    {
        relative.rsplit_once(['/', '\\'])
    }
    #[cfg(not(windows))]
    {
        relative.rsplit_once('/')
    }
}

/// The file name and folder parts of a path relative to a video's folder.
fn relative_parts(relative: &str) -> (&str, &str) {
    split_relative(relative).map_or((relative, ""), |(folder, name)| (name, folder))
}

/// The parent folders of `relative` with the casing already on disk below
/// `movie_dir`, so a template cannot create a second folder that differs only
/// by case. New folders keep their rendered case.
fn reuse_folder_case(movie_dir: &Path, relative: &str) -> String {
    let (name, folder) = relative_parts(relative);
    if folder.is_empty() {
        return relative.to_owned();
    }
    let mut current = movie_dir.to_path_buf();
    let mut parts = Vec::new();
    #[cfg(windows)]
    let path_parts = folder.split(['/', '\\']);
    #[cfg(not(windows))]
    let path_parts = folder.split('/');
    for part in path_parts {
        let existing = std::fs::read_dir(&current).ok().and_then(|entries| {
            entries.flatten().find_map(|entry| {
                let entry_name = entry.file_name();
                let text = entry_name.to_str()?;
                (same_name(text, part) && entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .then(|| text.to_owned())
            })
        });
        let chosen = existing.unwrap_or_else(|| part.to_owned());
        current.push(&chosen);
        parts.push(chosen);
    }
    let folder = parts.join("/");
    if name.is_empty() {
        folder
    } else {
        format!("{folder}/{name}")
    }
}

/// Records the subtitle rows of the sidecars an import just placed next to
/// a video (docs/09-filesystem.md, "Sidecar subtitles"). Names are read
/// with the same rule a scan uses, so a file without a language suffix is
/// recorded as `und` and a language or kind alias is stored normalized.
/// A recording failure never fails the import: the sidecar files are in
/// place and the next scan records them.
async fn record_placed_sidecars(
    db: &DatabaseConnection,
    target: db::subtitles::Target,
    video_name: &str,
    placed: &[PathBuf],
    folder_prefix: &str,
) {
    let found: Vec<db::subtitles::Found> = placed
        .iter()
        .filter_map(|path| path.file_name())
        .filter_map(|name| name.to_str())
        .filter_map(|name| {
            unseenarr_core::subtitle::parse_sidecar(video_name, name).map(|sidecar| {
                db::subtitles::Found {
                    language: sidecar.language,
                    kind: sidecar.kind,
                    relative_path: if folder_prefix.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{folder_prefix}/{name}")
                    },
                }
            })
        })
        .collect();
    if found.is_empty() {
        return;
    }
    if let Err(error) = db::subtitles::record_external(db, target, &found).await {
        tracing::warn!(%error, file = target.file_id(), "could not record the imported subtitle sidecars");
    }
}

/// Places the sidecar files of the source video next to the target video.
/// A destination that exists is left alone. Returns the files it placed.
fn import_sidecars(
    source: &Path,
    target: &Path,
    extensions: &[String],
    use_hardlinks: bool,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), ImportError> {
    let mut placed = Vec::new();
    let mut skipped = Vec::new();
    let (Some(dir), Some(source_stem), Some(target_stem)) =
        (source.parent(), source.file_stem(), target.file_stem())
    else {
        return Ok((placed, skipped));
    };
    let target_stem = target_stem.to_string_lossy();
    for (path, suffix) in sidecars(dir, &source_stem.to_string_lossy(), extensions)? {
        let destination = target.with_file_name(format!("{target_stem}{suffix}"));
        if destination.exists() {
            tracing::warn!(source = %path.display(), destination = %destination.display(), "skipped sidecar because the destination already exists");
            skipped.push(destination);
            continue;
        }
        check_path(&destination)?;
        place(&path, &destination, use_hardlinks)?;
        placed.push(destination);
    }
    Ok((placed, skipped))
}

/// The folder of a movie or show, refused when the stored name would lead out
/// of the root folder (docs/11-security.md).
fn library_dir(root: &str, folder_name: &str) -> Result<PathBuf, ImportError> {
    crate::movies::movie_dir(root, folder_name)
        .ok_or_else(|| ImportError::Invalid(format!("unsafe folder name {folder_name:?}")))
}

/// Removes the previous managed file of a profile after its replacement is
/// recorded, moving it into the recycle bin when one is configured, with the
/// sidecar files the importer placed for it (kept in the import history).
/// Other profiles and files a user added are left alone. Returns a warning
/// for a failed subtitle discard after the file left the disk, and an error
/// when the file stays on disk.
async fn remove_replaced(
    db: &DatabaseConnection,
    root: &str,
    folder_name: &str,
    old: &db::entities::movie_files::Model,
    keep: &[PathBuf],
    bin: Option<&Path>,
) -> Result<Option<String>, String> {
    let Some(dir) = crate::movies::movie_dir(root, folder_name) else {
        tracing::warn!(file = old.id, path = %old.relative_path, "kept a replaced file outside the movie folder");
        return Err(kept_outside_warning(&old.relative_path, "movie"));
    };
    let Some(path) = crate::movies::movie_file_path(&dir, &old.relative_path) else {
        tracing::warn!(file = old.id, path = %old.relative_path, "kept a replaced file outside the movie folder");
        return Err(kept_outside_warning(&old.relative_path, "movie"));
    };
    let subtitles = match crate::subtitles::SubtitleDiscard::prepare(
        db,
        &dir,
        crate::subtitles::VideoFile {
            target: db::subtitles::Target::MovieFile(old.id),
            relative_path: &old.relative_path,
            added_at: &old.added_at,
        },
        crate::subtitles::HistoryOwner::Movie(old.movie_id),
        keep,
        crate::subtitles::DiscardTarget::Bin(bin),
    )
    .await
    {
        Ok(subtitles) => subtitles,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not prepare to remove the replaced file's subtitles");
            return Err(removal_warning(&old.relative_path, error));
        }
    };
    let removal = path.clone();
    let bin_for_removal = bin.map(Path::to_path_buf);
    let relative = old.relative_path.clone();
    let removed = tokio::task::spawn_blocking(move || {
        crate::recycle_bin::discard_with(bin_for_removal.as_deref(), &removal, &relative)
    })
    .await;
    let failure = match removed {
        Ok(Ok(())) => None,
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(error) => Some(error.to_string()),
    };
    if let Some(error) = failure {
        tracing::warn!(path = %path.display(), error, "could not remove the replaced file");
        return Err(removal_warning(&old.relative_path, error));
    }
    let mut warning = None;
    if let Err(error) = subtitles.execute().await {
        tracing::warn!(path = %path.display(), %error, "could not remove the replaced file's subtitles");
        warning = Some(subtitle_removal_warning(&old.relative_path, error));
    }
    crate::movies::prune_empty_parents(&path, &dir);
    if let Err(error) = db::movies::delete_file(db, old.id).await {
        tracing::warn!(file = old.id, %error, "could not forget the replaced file");
    }
    Ok(warning)
}

/// Removes one optional replaced movie file and splits the result into the
/// deleted file and any warnings.
async fn remove_movie_old(
    context: &Context<'_>,
    root_path: &str,
    folder_name: &str,
    old: Option<&db::entities::movie_files::Model>,
    keep: &[PathBuf],
) -> (Vec<DeletedFile>, Vec<String>) {
    let Some(old) = old else {
        return (Vec::new(), Vec::new());
    };
    match remove_replaced(
        context.db,
        root_path,
        folder_name,
        old,
        keep,
        context.recycle_bin.as_deref(),
    )
    .await
    {
        Ok(warning) => (vec![DeletedFile::of(old)], warning.into_iter().collect()),
        Err(warning) => (Vec::new(), vec![warning]),
    }
}

/// Writes an imported history row for a promoted movie target when a
/// replaced file warned.
async fn record_movie_warnings(
    context: &Context<'_>,
    movie_id: i32,
    download: &downloads::Model,
    file: &db::entities::movie_files::Model,
    source_path: Option<&str>,
    warnings: &[String],
) -> Result<(), ImportError> {
    if warnings.is_empty() {
        return Ok(());
    }
    let history = serde_json::json!({
        "downloadId": download.id,
        "clientDownloadId": download.client_download_id,
        "sourcePath": source_path,
        "relativePath": file.relative_path,
        "fileId": file.id,
        "qualityId": download.quality_id,
        "size": file.size,
        "hardlink": false,
        "sidecars": [],
        "skipped": warnings,
        "message": warnings.join("; "),
    });
    db::history::record_imported(context.db, movie_id, history.to_string())
        .await
        .map_err(failed)?;
    Ok(())
}

/// Checks the platform path limit before anything is written.
pub fn check_path(path: &Path) -> Result<(), ImportError> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let units = path.as_os_str().encode_wide().count();
        if units > 259 {
            return Err(ImportError::Invalid(format!(
                "the target path is too long for Windows: {} characters",
                units
            )));
        }
        for component in path.components() {
            if component.as_os_str().encode_wide().count() > 255 {
                return Err(ImportError::Invalid(
                    "a target path component is longer than 255 characters".to_owned(),
                ));
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if path.as_os_str().as_bytes().len() > 4095 {
            return Err(ImportError::Invalid(
                "the target path is longer than 4095 bytes".to_owned(),
            ));
        }
        for component in path.components() {
            if component.as_os_str().as_bytes().len() > 255 {
                return Err(ImportError::Invalid(
                    "a target path component is longer than 255 bytes".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Refuses an import that cannot fit. The nearest existing ancestor of the
/// target folder is the filesystem the file lands on.
pub fn check_free_space(target_dir: &Path, size: u64) -> Result<(), ImportError> {
    let mut probe = target_dir;
    while !probe.exists() {
        match probe.parent() {
            Some(parent) => probe = parent,
            None => return Ok(()),
        }
    }
    let available = fs4::available_space(probe).map_err(|error| {
        ImportError::Io(io::Error::new(
            error.kind(),
            format!("{}: {error}", probe.display()),
        ))
    })?;
    if available < size {
        return Err(ImportError::Invalid(format!(
            "not enough free space for {} bytes: {} available",
            size, available
        )));
    }
    Ok(())
}

/// Reads the source path. A path below a regular file reports `NotFound` on
/// Windows, as a missing path does; it is an I/O problem, not a moved source.
fn source_metadata(path: &Path) -> Result<std::fs::Metadata, ImportError> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut ancestor = path.parent();
            while let Some(current) = ancestor {
                match std::fs::metadata(current) {
                    Ok(metadata) if !metadata.is_dir() => {
                        return Err(ImportError::Io(io::Error::new(
                            error.kind(),
                            format!("{}: {error}", path.display()),
                        )));
                    }
                    Ok(_) => break,
                    Err(_) => ancestor = current.parent(),
                }
            }
            Err(ImportError::NotFound(format!(
                "the source {} does not exist",
                path.display()
            )))
        }
        Err(error) => Err(ImportError::Io(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        ))),
    }
}

/// Finds the largest non-sample video file of a completed download.
pub fn find_source_video(content: &Path) -> Result<PathBuf, ImportError> {
    let metadata = source_metadata(content)?;
    if metadata.is_file() {
        let name = content.file_name().unwrap_or_default().to_string_lossy();
        if is_movie_video(&name) && !is_sample(&name) {
            return Ok(content.to_path_buf());
        }
        return Err(ImportError::Invalid(format!(
            "{} is not a movie video file",
            content.display()
        )));
    }
    if !metadata.is_dir() {
        return Err(ImportError::Invalid(format!(
            "{} is neither a file nor a directory",
            content.display()
        )));
    }
    let mut best: Option<(u64, PathBuf)> = None;
    walk_videos(content, &mut best)?;
    best.map(|(_, path)| path).ok_or_else(|| {
        ImportError::NoVideo(format!("{} holds no movie video file", content.display()))
    })
}

fn walk_videos(dir: &Path, best: &mut Option<(u64, PathBuf)>) -> Result<(), ImportError> {
    for entry in std::fs::read_dir(dir).map_err(|error| {
        ImportError::Io(io::Error::new(
            error.kind(),
            format!("{}: {error}", dir.display()),
        ))
    })? {
        let entry = entry.map_err(ImportError::Io)?;
        let file_type = entry.file_type().map_err(ImportError::Io)?;
        let name = entry.file_name().to_string_lossy().to_string();
        if is_temp_file_name(&name) {
            continue;
        }
        if file_type.is_dir() {
            if !is_extras_folder(&name) {
                walk_videos(&entry.path(), best)?;
            }
            continue;
        }
        if !file_type.is_file() || !is_movie_video(&name) || is_sample(&name) {
            continue;
        }
        let size = entry.metadata().map_err(ImportError::Io)?.len();
        if best.as_ref().is_none_or(|(current, _)| size > *current) {
            *best = Some((size, entry.path()));
        }
    }
    Ok(())
}

/// A sample is a file with a `sample` word in its name, like Radarr skips.
pub fn is_sample(file_name: &str) -> bool {
    file_name
        .to_ascii_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '\'')
        .any(|word| word == "sample")
}

/// Facts that `target_name` reads from the database: the movie's collection
/// title and the custom formats its release matches.
#[derive(Debug, Default)]
struct TargetFacts {
    collection: Option<String>,
    custom_formats: Vec<CustomFormatFacts>,
}

async fn target_facts(
    db: &DatabaseConnection,
    movie: &db::movies::Movie,
    download: &downloads::Model,
) -> Result<TargetFacts, ImportError> {
    let collection = match movie.model.collection_id {
        Some(id) => db::collections::find(db, id)
            .await
            .map_err(failed)?
            .map(|collection| collection.title),
        None => None,
    };
    let formats = db::custom_formats::list(db).await.map_err(failed)?;
    let parsed = release::parse(&download.release_title);
    let language_ids =
        release_language_ids(&parsed.languages, movie.model.original_language.as_deref());
    let stored_flags = download_indexer_flags(download);
    let mut info = release_info_from_parsed(
        &download.release_title,
        &parsed,
        &language_ids,
        download.size,
        &[],
        Some(movie.model.year),
    );
    info.indexer_flags = stored_flags.as_deref();
    let mut custom_formats = Vec::new();
    for row in formats {
        let specifications: Vec<Specification> = match serde_json::from_value(row.specifications) {
            Ok(specifications) => specifications,
            Err(error) => {
                tracing::warn!(
                    custom_format_id = row.id,
                    %error,
                    "skipping custom format with unreadable specifications"
                );
                continue;
            }
        };
        let format = CustomFormat {
            include_custom_format_when_renaming: row.include_when_renaming,
            name: row.name.clone(),
            kind: MediaKind::parse(&row.media_kind).unwrap_or_default(),
            specifications,
        };
        if format.matches(&info) {
            custom_formats.push(CustomFormatFacts {
                name: row.name,
                include_when_renaming: row.include_when_renaming,
            });
        }
    }
    Ok(TargetFacts {
        collection,
        custom_formats,
    })
}

/// The `{MediaInfo ...}` facts parsed from the release title. Files are not
/// probed (docs/09-filesystem.md, "Naming templates").
pub(crate) fn media_facts(parsed: &ParsedRelease) -> Option<MediaFacts> {
    let video_codec = parsed
        .codec
        .map(|codec| match codec {
            Codec::X264 => "x264",
            Codec::X265 => "x265",
            Codec::Av1 => "AV1",
            Codec::Xvid => "XviD",
        })
        .unwrap_or_default()
        .to_owned();
    let audio_codec = parsed
        .audio
        .iter()
        .find(|audio| !matches!(audio, Audio::Atmos))
        .or_else(|| parsed.audio.first())
        .map(|audio| match audio {
            Audio::Aac => "AAC",
            Audio::Ac3 => "AC3",
            Audio::Eac3 => "EAC3",
            Audio::Dts => "DTS",
            Audio::DtsHdMa => "DTS-HD MA",
            Audio::TrueHd => "TrueHD",
            Audio::Atmos => "Atmos",
        })
        .unwrap_or_default()
        .to_owned();
    let audio_channels = parsed.audio_channels.clone().unwrap_or_default();
    let video_dynamic_range_type = parsed
        .hdr
        .iter()
        .map(|hdr| match hdr {
            Hdr::Hdr10 => "HDR10",
            Hdr::Hdr10Plus => "HDR10+",
            Hdr::DolbyVision => "DV",
        })
        .collect::<Vec<_>>()
        .join(" ");
    let three_d = parsed.three_d;
    if video_codec.is_empty()
        && audio_codec.is_empty()
        && audio_channels.is_empty()
        && video_dynamic_range_type.is_empty()
        && !three_d
    {
        return None;
    }
    Some(MediaFacts {
        video_codec,
        audio_codec,
        audio_channels,
        video_dynamic_range_type,
        three_d,
    })
}

/// The target file name for an imported movie file, with the source
/// extension. With `rename_movies` off (the default) the file keeps its
/// cleaned original name. With it on the name comes from the movie file
/// template, with the release, collection and custom format facts that the
/// caller loaded. [`target_name`] reads the release facts only.
pub fn target_name(
    naming: &NamingConfig,
    movie: &db::entities::movies::Model,
    download: &downloads::Model,
    source: &Path,
) -> String {
    target_name_with(naming, movie, download, source, &TargetFacts::default())
}

fn target_name_with(
    naming: &NamingConfig,
    movie: &db::entities::movies::Model,
    download: &downloads::Model,
    source: &Path,
    extra: &TargetFacts,
) -> String {
    let facts = MovieFacts {
        title: movie.title.clone(),
        original_title: movie.original_title.clone(),
        year: movie.year,
        collection: extra.collection.clone(),
        imdb_id: movie.imdb_id.clone(),
        tmdb_id: movie.tmdb_id,
    };
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string());
    let release_name = if download.release_title.trim().is_empty() {
        stem.as_deref().unwrap_or_default()
    } else {
        download.release_title.as_str()
    };
    let parsed = release::parse(release_name);
    let rendered = if naming.rename_movies {
        let file = FileFacts {
            quality: Quality::from_id(download.quality_id).map(|quality| QualityFacts {
                title: quality.name().to_owned(),
                version: parsed.version,
            }),
            media: media_facts(&parsed),
            release_group: parsed.release_group.clone(),
            edition: parsed.edition.clone(),
            scene_name: Some(download.release_title.clone()),
            original_file_name: stem,
            custom_formats: extra.custom_formats.clone(),
        };
        naming.movie_file(&facts, &file).trim().to_owned()
    } else {
        match &stem {
            Some(stem) => naming.original_file_name(stem),
            None => String::new(),
        }
    };
    let base = if rendered.is_empty() {
        format!("{} ({})", movie.title, movie.year)
    } else {
        rendered
    };
    let extension = source
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "mkv".to_owned());
    if base
        .to_ascii_lowercase()
        .ends_with(&format!(".{extension}"))
    {
        base
    } else {
        format!("{base}.{extension}")
    }
}

/// The stored indexer flags of a download, or `None` when they are unknown.
fn download_indexer_flags(download: &downloads::Model) -> Option<Vec<i32>> {
    crate::releases::stored_indexer_flags(download.indexer_flags.as_ref())
}

/// The file row of a movie import, with the scene name, release group and
/// edition from the download's release title or the source file stem.
fn movie_new_file(
    download: &downloads::Model,
    source: &Path,
    relative_path: String,
    size: i64,
    languages: Vec<String>,
) -> db::movies::NewFile {
    let title = download.release_title.trim();
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string());
    let release_name = if title.is_empty() {
        stem.as_deref().unwrap_or_default()
    } else {
        title
    };
    let parsed = release::parse(release_name);
    let scene_name = (!release_name.is_empty()).then(|| release_name.to_owned());
    db::movies::NewFile {
        relative_path,
        size,
        quality_id: download.quality_id,
        languages,
        scene_name,
        release_group: parsed.release_group,
        edition: parsed.edition,
        indexer_flags: download_indexer_flags(download),
    }
}

/// Fills the missing scene name, release group and edition of an unmanaged
/// file from `download`, replaces its indexer flags with those of the
/// claiming release, and makes it the managed file of `profile_id`.
async fn promote_movie_file(
    context: &Context<'_>,
    profile_id: i32,
    download: &downloads::Model,
    source: &Path,
    existing: &db::entities::movie_files::Model,
) -> Result<(), ImportError> {
    let file = movie_new_file(
        download,
        source,
        existing.relative_path.clone(),
        existing.size,
        Vec::new(),
    );
    db::movies::claim_file(context.db, existing.id, profile_id, &file)
        .await
        .map_err(movie_failed)?;
    Ok(())
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn existing_target(dir: &Path, name: &str) -> Result<Option<PathBuf>, ImportError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ImportError::Io(error)),
    };
    for entry in entries {
        let entry = entry.map_err(ImportError::Io)?;
        let entry_name = entry.file_name();
        let entry_name = entry_name.to_string_lossy();
        if is_temp_file_name(&entry_name) {
            continue;
        }
        if same_name(&entry_name, name) {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

pub(crate) fn is_cross_device(error: &io::Error) -> bool {
    error.raw_os_error() == Some(CROSS_DEVICE_ERROR)
}

/// The suffix of a temporary file this app writes before a rename. The
/// marker keeps scans and cleanups from touching other programs' temp files.
const TEMP_SUFFIX: &str = ".unseenarr.tmp";
/// The longest file name the filesystems the library supports accept.
const MAX_FILE_NAME: usize = 255;
#[cfg(windows)]
const PATH_LIMIT: usize = 259;
#[cfg(unix)]
const PATH_LIMIT: usize = 4095;

fn path_within_limits(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().count() <= PATH_LIMIT
            && path
                .components()
                .all(|component| component.as_os_str().encode_wide().count() <= MAX_FILE_NAME)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().len() <= PATH_LIMIT
            && path
                .components()
                .all(|component| component.as_os_str().as_bytes().len() <= MAX_FILE_NAME)
    }
}

/// The name a copy writes before renaming it to `target`: a hidden file in
/// the target folder, so a partial copy never sits under the library name.
/// A name that does not fit the filesystem path limit falls back to a short
/// hash-based name that still carries the marker.
pub(crate) fn temp_path(target: &Path) -> io::Result<PathBuf> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "cannot write {} through a temporary file: the name is not UTF-8",
                    target.display()
                ),
            )
        })?;
    let candidate = target.with_file_name(format!(".{name}{TEMP_SUFFIX}"));
    if path_within_limits(&candidate) {
        return Ok(candidate);
    }
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    let hash = format!("{:016x}", hasher.finish());
    let prefixed = target.with_file_name(format!(".unseenarr-{hash}{TEMP_SUFFIX}"));
    if path_within_limits(&prefixed) {
        return Ok(prefixed);
    }
    for length in (1..hash.len()).rev() {
        let candidate = target.with_file_name(format!(".{}{TEMP_SUFFIX}", &hash[..length]));
        if path_within_limits(&candidate) {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "cannot write {} through a temporary file: the temporary path would exceed the filesystem limit",
            target.display()
        ),
    ))
}

/// Whether `name` is a temporary file this app writes before a rename.
pub(crate) fn is_temp_file_name(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(TEMP_SUFFIX))
        .is_some_and(|inner| !inner.is_empty() && inner != "." && inner != "..")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TempClaimKind {
    Writing,
    Removing,
}

struct TempClaims {
    claims: Mutex<HashMap<PathBuf, TempClaimKind>>,
    released: Condvar,
}

static TEMP_CLAIMS: LazyLock<TempClaims> = LazyLock::new(|| TempClaims {
    claims: Mutex::new(HashMap::new()),
    released: Condvar::new(),
});

fn temp_claims() -> std::sync::MutexGuard<'static, HashMap<PathBuf, TempClaimKind>> {
    TEMP_CLAIMS
        .claims
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn temp_key(path: &Path) -> PathBuf {
    let Some(name) = path.file_name() else {
        return path.to_path_buf();
    };
    let name = name.to_string_lossy().to_lowercase();
    match path.parent().and_then(|parent| parent.canonicalize().ok()) {
        Some(parent) => parent.join(name),
        None => path.with_file_name(name),
    }
}

/// Claims a temporary file in this process, so cleanup and another writer
/// leave it alone until the guard drops.
struct TempClaim {
    key: PathBuf,
}

impl TempClaim {
    fn writing(temp: &Path) -> io::Result<Self> {
        let key = temp_key(temp);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut claims = temp_claims();
        loop {
            match claims.get(&key) {
                None => {
                    claims.insert(key.clone(), TempClaimKind::Writing);
                    return Ok(Self { key });
                }
                Some(TempClaimKind::Writing) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} is already being written", temp.display()),
                    ));
                }
                Some(TempClaimKind::Removing) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            format!("{} is being removed", temp.display()),
                        ));
                    }
                    let (next, _) = TEMP_CLAIMS
                        .released
                        .wait_timeout(claims, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    claims = next;
                }
            }
        }
    }

    fn removing(path: &Path) -> Option<Self> {
        let key = temp_key(path);
        let mut claims = temp_claims();
        if claims.contains_key(&key) {
            return None;
        }
        claims.insert(key.clone(), TempClaimKind::Removing);
        Some(Self { key })
    }
}

impl Drop for TempClaim {
    fn drop(&mut self) {
        temp_claims().remove(&self.key);
        TEMP_CLAIMS.released.notify_all();
    }
}

#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "clears the Windows read-only attribute before deleting the file"
)]
fn clear_read_only(path: &Path) -> io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    if !permissions.readonly() {
        return Ok(());
    }
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)
}

#[cfg(not(windows))]
fn clear_read_only(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Removes `path`, clearing a read-only attribute first when the platform
/// refuses to delete such a file. A symlink is never followed to clear its
/// target's attributes.
pub(crate) fn remove_file_clearing_readonly(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                && !std::fs::symlink_metadata(path)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink()) =>
        {
            clear_read_only(path)?;
            std::fs::remove_file(path)
        }
        other => other,
    }
}

/// Removes a folder tree, clearing read-only attributes on every file first
/// so Windows can remove a tree it copied from a read-only source.
pub(crate) fn remove_dir_all_clearing_readonly(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return match remove_file_clearing_readonly(path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            };
        }
        Ok(_) => {}
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() && !file_type.is_symlink() {
            remove_dir_all_clearing_readonly(&child)?;
        } else {
            match remove_file_clearing_readonly(&child) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            clear_read_only(path)?;
            std::fs::remove_dir(path)
        }
        Err(error) => Err(error),
    }
}

/// Writes `target` through a temporary file in its folder, syncs it in
/// `write`, and renames it into place. A failure removes the temporary file.
pub(crate) fn write_temp_file(
    target: &Path,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let temp = temp_path(target)?;
    let _claim = TempClaim::writing(&temp)?;
    match remove_file_clearing_readonly(&temp) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if let Err(error) = write(&temp).and_then(|()| std::fs::rename(&temp, target)) {
        if let Err(cleanup) = remove_file_clearing_readonly(&temp)
            && cleanup.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(
                path = %temp.display(),
                %cleanup,
                "could not remove the temporary file after a failed write"
            );
        }
        return Err(error);
    }
    Ok(())
}

/// Removes a temporary file a crashed copy left behind, unless a write in
/// this process is using it now. The claim stays held across the delete so
/// a writer cannot start in between.
pub(crate) fn remove_stale_temp_file(path: &Path) {
    let Some(_claim) = TempClaim::removing(path) else {
        return;
    };
    match remove_file_clearing_readonly(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not remove a stale temporary file");
        }
    }
}

/// Removes stale temporary files from the movie folder and the target
/// folder, so a target in a sub-folder still cleans the folder root too.
fn cleanup_import_temp_files(movie_dir: &Path, target_dir: &Path) {
    cleanup_stale_temp_files(movie_dir);
    if target_dir != movie_dir {
        cleanup_stale_temp_files(target_dir);
    }
}

/// Removes the stale temporary files directly inside `dir`.
pub(crate) fn cleanup_stale_temp_files(dir: &Path) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(path = %dir.display(), %error, "could not read a folder for stale temporary files");
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_temp_file_name(name) {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            remove_stale_temp_file(&entry.path());
        }
    }
}

#[cfg(test)]
static SWAP_FAILURE: std::sync::Mutex<Option<(&'static str, PathBuf)>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
static FORCE_CROSS_DEVICE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn fail_next_swap_step(step: &'static str, target: &Path) {
    *SWAP_FAILURE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((step, target.to_path_buf()));
}

#[cfg(test)]
fn force_cross_device_next(target: &Path) {
    *FORCE_CROSS_DEVICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(target.to_path_buf());
}

fn swap_failpoint(_step: &str, _target: &Path) -> Result<(), ImportError> {
    #[cfg(test)]
    {
        let mut guard = SWAP_FAILURE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((pending, path)) = guard.as_ref()
            && *pending == _step
            && path == _target
        {
            let step = *pending;
            *guard = None;
            drop(guard);
            return Err(ImportError::Failed(format!(
                "injected failure at step {step}"
            )));
        }
    }
    Ok(())
}

fn take_force_cross_device(_target: &Path) -> bool {
    #[cfg(test)]
    {
        let mut guard = FORCE_CROSS_DEVICE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.as_deref() == Some(_target) {
            *guard = None;
            return true;
        }
    }
    false
}

/// The relative path of a sidecar next to `relative`'s video.
fn sibling_relative(relative: &str, name: &std::ffi::OsStr) -> String {
    let name = name.to_string_lossy();
    match split_relative(relative) {
        Some((folder, _)) => format!("{folder}/{name}"),
        None => name.into_owned(),
    }
}

fn metadata_len(path: &Path) -> Result<Option<u64>, ImportError> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(meta.len())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ImportError::Io(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        ))),
    }
}

fn canonical_or_none(path: &Path) -> Result<Option<PathBuf>, ImportError> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ImportError::Io(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        ))),
    }
}

fn same_canonical_entry(source: &Path, target: &Path) -> Result<bool, ImportError> {
    let source = canonical_or_none(source)?;
    let target = canonical_or_none(target)?;
    Ok(matches!(
        (source, target),
        (Some(source), Some(target)) if source == target
    ))
}

/// The identity of one manually chosen source file when it was validated.
/// Placing it checks the path again and checks the opened file's metadata,
/// so a swap to a symlink or another file is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceIdentity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    creation_time: u64,
    #[cfg(windows)]
    last_write_time: u64,
}

impl SourceIdentity {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(windows)]
            creation_time: meta.creation_time(),
            #[cfg(windows)]
            last_write_time: meta.last_write_time(),
        }
    }

    fn matches(&self, meta: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        if !meta.is_file() || meta.len() != self.len || meta.modified().ok() != self.modified {
            return false;
        }
        #[cfg(unix)]
        {
            if meta.dev() != self.dev || meta.ino() != self.ino {
                return false;
            }
        }
        #[cfg(windows)]
        {
            if meta.creation_time() != self.creation_time
                || meta.last_write_time() != self.last_write_time
            {
                return false;
            }
        }
        true
    }

    pub(crate) fn capture(path: &Path) -> Result<Self, ImportError> {
        let meta = std::fs::symlink_metadata(path).map_err(|error| {
            ImportError::Io(io::Error::new(
                error.kind(),
                format!("{}: {error}", path.display()),
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(ImportError::Invalid(format!(
                "the source {} is a symbolic link",
                path.display()
            )));
        }
        if !meta.is_file() {
            return Err(ImportError::Invalid(format!(
                "the source {} is not a file",
                path.display()
            )));
        }
        Ok(Self::from_metadata(&meta))
    }

    pub(crate) fn verify(&self, path: &Path) -> Result<(), ImportError> {
        let meta = std::fs::symlink_metadata(path).map_err(|error| {
            ImportError::Io(io::Error::new(
                error.kind(),
                format!("{}: {error}", path.display()),
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(ImportError::Invalid(format!(
                "the source {} is a symbolic link",
                path.display()
            )));
        }
        if !self.matches(&meta) {
            return Err(ImportError::Invalid(format!(
                "the source {} changed during the import",
                path.display()
            )));
        }
        Ok(())
    }

    fn open(&self, path: &Path) -> io::Result<File> {
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?
        };
        #[cfg(not(unix))]
        let file = {
            if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("the source {} is a symbolic link", path.display()),
                ));
            }
            File::open(path)?
        };
        let meta = file.metadata()?;
        if !self.matches(&meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the source {} changed during the import", path.display()),
            ));
        }
        Ok(file)
    }
}

async fn verify_source_off_thread(
    source: &Path,
    expected: Option<&SourceIdentity>,
) -> Result<(), ImportError> {
    let Some(expected) = expected.cloned() else {
        return Ok(());
    };
    let source = source.to_path_buf();
    tokio::task::spawn_blocking(move || expected.verify(&source))
        .await
        .map_err(join_failed)?
}

fn verify_placed_entry(identity: &SourceIdentity, target: &Path) -> Result<(), ImportError> {
    let meta = std::fs::symlink_metadata(target).map_err(ImportError::Io)?;
    if meta.file_type().is_symlink() || !identity.matches(&meta) {
        let _ = remove_file_clearing_readonly(target);
        return Err(ImportError::Invalid(format!(
            "the source changed while placing {}",
            target.display()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct SourceInspection {
    source_available: bool,
    size: u64,
    same_entry: bool,
    same_placement: bool,
    hardlinked: bool,
}

fn inspect_source(source: &Path, target: &Path) -> Result<SourceInspection, ImportError> {
    let source_size = metadata_len(source)?;
    let same_entry = match source_size {
        Some(_) => same_canonical_entry(source, target)?,
        None => false,
    };
    let size = match source_size {
        Some(size) => size,
        None => metadata_len(target)?.ok_or_else(|| {
            ImportError::NotFound(format!("the target {} does not exist", target.display()))
        })?,
    };
    let source_available = source_size.is_some();
    let same = source_available && (same_entry || same_placement(source, target));
    let hardlinked = source_available && !same_entry && is_hardlink(source, target);
    Ok(SourceInspection {
        source_available,
        size,
        same_entry,
        same_placement: same,
        hardlinked,
    })
}

async fn inspect_source_off_thread(
    source: &Path,
    target: &Path,
) -> Result<SourceInspection, ImportError> {
    let source = source.to_path_buf();
    let target = target.to_path_buf();
    tokio::task::spawn_blocking(move || inspect_source(&source, &target))
        .await
        .map_err(join_failed)?
}

async fn same_placement_off_thread(source: &Path, target: &Path) -> bool {
    let source = source.to_path_buf();
    let target = target.to_path_buf();
    match tokio::task::spawn_blocking(move || same_placement(&source, &target)).await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(%error, "could not compare the source and target files");
            false
        }
    }
}

async fn is_hardlink_off_thread(source: &Path, target: &Path) -> bool {
    let source = source.to_path_buf();
    let target = target.to_path_buf();
    match tokio::task::spawn_blocking(move || is_hardlink(&source, &target)).await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(%error, "could not compare the source and target files");
            false
        }
    }
}

async fn remove_moved_source(source: &Path, target: &Path) -> Result<(), ImportError> {
    let source = source.to_path_buf();
    let target = target.to_path_buf();
    tokio::task::spawn_blocking(move || {
        swap_failpoint("remove_source", &target)?;
        if let Err(error) = remove_file_clearing_readonly(&source) {
            return Err(ImportError::Failed(format!(
                "could not remove moved source {}: {error}",
                source.display()
            )));
        }
        Ok(())
    })
    .await
    .map_err(join_failed)?
}

/// Backs `source` up into `bin` at `relative`, leaving `source` in place.
/// A hardlink is used when possible, otherwise a synced copy through a
/// temporary file. A failed backup removes its empty timestamp folder.
fn backup_to_bin(bin: &Path, source: &Path, relative: &str) -> Result<(), ImportError> {
    let reservation =
        crate::recycle_bin::reserve_in_bin(bin, source, relative).map_err(ImportError::Io)?;
    let target = reservation.target();
    let result = match std::fs::hard_link(source, target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(ImportError::Io(error)),
        Err(_) => write_temp_file(target, |temp| copy_file(source, temp)).map_err(ImportError::Io),
    };
    match result {
        Ok(()) => {
            reservation.commit();
            Ok(())
        }
        Err(error) => {
            drop(reservation);
            Err(error)
        }
    }
}

fn ensure_backup(
    backed_up: &mut bool,
    bin: Option<&Path>,
    target: &Path,
    relative: &str,
) -> Result<(), ImportError> {
    if *backed_up {
        return Ok(());
    }
    if let Some(bin) = bin {
        swap_failpoint("backup", target)?;
        backup_to_bin(bin, target, relative)?;
    }
    *backed_up = true;
    Ok(())
}

fn devices_differ(source: &Path, target: &Path) -> bool {
    match (device_of(source), device_of(target)) {
        (Some(source), Some(target)) => source != target,
        _ => false,
    }
}

fn validate_temp_path(target: &Path) -> Result<(), ImportError> {
    temp_path(target).map(|_| ()).map_err(ImportError::Io)
}

/// Copies `source` into `target` over several steps for a cross-device move:
/// the copy lands in the temporary marker file first, the target is replaced
/// by a rename, and only then is the source removed.
fn move_cross_device_over(
    source: &Path,
    target: &Path,
    size: u64,
    skip_free_space: bool,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    if let Some(identity) = expected {
        identity.verify(source)?;
    }
    if !skip_free_space {
        check_free_space(target.parent().unwrap_or(target), size)?;
    }
    write_temp_file(target, |temp| {
        copy_file_with_identity(source, temp, expected)
    })
    .map_err(ImportError::Io)?;
    swap_failpoint("remove_source", target)?;
    if let Some(identity) = expected {
        identity.verify(source)?;
    }
    if let Err(error) = remove_file_clearing_readonly(source) {
        return Err(ImportError::Failed(format!(
            "could not remove moved source {}: {error}",
            source.display()
        )));
    }
    Ok(Placement {
        hardlinked: false,
        cross_device: true,
    })
}

/// Puts `source` over `target`, keeping the target present until the new
/// content is renamed over it. Path, source and free-space checks run before
/// the old target is copied into the recycle bin.
#[allow(clippy::too_many_arguments)]
fn replace_video_file(
    source: &Path,
    target: &Path,
    relative: &str,
    bin: Option<&Path>,
    use_hardlinks: bool,
    skip_free_space: bool,
    move_source: bool,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    if let Some(identity) = expected {
        identity.verify(source)?;
    }
    if same_canonical_entry(source, target)? {
        return Ok(Placement {
            hardlinked: false,
            cross_device: false,
        });
    }
    check_path(target)?;
    let size = metadata_len(source)?.ok_or_else(|| {
        ImportError::NotFound(format!("the source {} does not exist", source.display()))
    })?;
    swap_failpoint("place", target)?;
    let mut backed_up = false;
    if move_source {
        let cross = take_force_cross_device(target) || devices_differ(source, target);
        if cross {
            validate_temp_path(target)?;
            if !skip_free_space {
                check_free_space(target.parent().unwrap_or(target), size)?;
            }
            ensure_backup(&mut backed_up, bin, target, relative)?;
            move_cross_device_over(source, target, size, skip_free_space, expected)?;
            return Ok(Placement {
                hardlinked: false,
                cross_device: true,
            });
        }
        ensure_backup(&mut backed_up, bin, target, relative)?;
        if let Some(identity) = expected {
            identity.verify(source)?;
        }
        return match std::fs::rename(source, target) {
            Ok(()) => {
                if let Some(identity) = expected {
                    verify_placed_entry(identity, target)?;
                }
                Ok(Placement {
                    hardlinked: false,
                    cross_device: false,
                })
            }
            Err(error) if is_cross_device(&error) => {
                tracing::warn!(
                    source = %source.display(),
                    target = %target.display(),
                    "move crosses filesystems; copying instead"
                );
                if !skip_free_space {
                    check_free_space(target.parent().unwrap_or(target), size)?;
                }
                move_cross_device_over(source, target, size, skip_free_space, expected)?;
                Ok(Placement {
                    hardlinked: false,
                    cross_device: true,
                })
            }
            Err(error) => Err(ImportError::Io(error)),
        };
    }
    if use_hardlinks && !devices_differ(source, target) {
        validate_temp_path(target)?;
        ensure_backup(&mut backed_up, bin, target, relative)?;
        if let Some(identity) = expected {
            identity.verify(source)?;
        }
        match write_temp_file(target, |temp| std::fs::hard_link(source, temp)) {
            Ok(()) => {
                if let Some(identity) = expected {
                    verify_placed_entry(identity, target)?;
                }
                return Ok(Placement {
                    hardlinked: true,
                    cross_device: false,
                });
            }
            Err(error) if is_cross_device(&error) => {
                tracing::warn!(
                    source = %source.display(),
                    target = %target.display(),
                    "hardlink crosses filesystems; copying instead"
                );
            }
            Err(error) => return Err(ImportError::Io(error)),
        }
        if !skip_free_space {
            check_free_space(target.parent().unwrap_or(target), size)?;
        }
        write_temp_file(target, |temp| {
            copy_file_with_identity(source, temp, expected)
        })
        .map_err(ImportError::Io)?;
        return Ok(Placement {
            hardlinked: false,
            cross_device: true,
        });
    }
    validate_temp_path(target)?;
    if !skip_free_space {
        check_free_space(target.parent().unwrap_or(target), size)?;
    }
    ensure_backup(&mut backed_up, bin, target, relative)?;
    write_temp_file(target, |temp| {
        copy_file_with_identity(source, temp, expected)
    })
    .map_err(ImportError::Io)?;
    Ok(Placement {
        hardlinked: false,
        cross_device: true,
    })
}

/// Puts a new sidecar over a destination path. An existing destination stays
/// in place until the new sidecar is renamed over it.
fn place_sidecar_over(
    source: &Path,
    destination: &Path,
    use_hardlinks: bool,
) -> Result<Placement, ImportError> {
    check_path(destination)?;
    if same_placement(source, destination) {
        return Ok(Placement {
            hardlinked: is_hardlink(source, destination),
            cross_device: false,
        });
    }
    if use_hardlinks {
        match write_temp_file(destination, |temp| std::fs::hard_link(source, temp)) {
            Ok(()) => {
                return Ok(Placement {
                    hardlinked: true,
                    cross_device: false,
                });
            }
            Err(error) if is_cross_device(&error) => {
                tracing::warn!(
                    source = %source.display(),
                    target = %destination.display(),
                    "sidecar hardlink crosses filesystems; copying instead"
                );
            }
            Err(error) => return Err(ImportError::Io(error)),
        }
    }
    write_temp_file(destination, |temp| copy_file(source, temp)).map_err(ImportError::Io)?;
    Ok(Placement {
        hardlinked: false,
        cross_device: true,
    })
}

/// The source sidecars of an upgrade and their destination names next to
/// the replacement video. The list is read before the video moves.
fn upgrade_sidecar_pairs(
    source: &Path,
    target: &Path,
    extensions: &[String],
) -> Result<Vec<(PathBuf, PathBuf)>, ImportError> {
    let (Some(dir), Some(source_stem), Some(target_stem)) =
        (source.parent(), source.file_stem(), target.file_stem())
    else {
        return Ok(Vec::new());
    };
    let target_stem = target_stem.to_string_lossy();
    let mut pairs = Vec::new();
    for (path, suffix) in sidecars(dir, &source_stem.to_string_lossy(), extensions)? {
        let destination = target.with_file_name(format!("{target_stem}{suffix}"));
        check_path(&destination)?;
        pairs.push((path, destination));
    }
    Ok(pairs)
}

async fn prepare_old_subtitles(
    context: &Context<'_>,
    dir: &Path,
    target: &Path,
    video: crate::subtitles::VideoFile<'_>,
    owner: crate::subtitles::HistoryOwner,
) -> Result<crate::subtitles::SubtitleDiscard, ImportError> {
    crate::subtitles::SubtitleDiscard::prepare(
        context.db,
        dir,
        video,
        owner,
        &[target.to_path_buf()],
        crate::subtitles::DiscardTarget::Bin(context.recycle_bin.as_deref()),
    )
    .await
    .map_err(|error| match error {
        crate::subtitles::DiscardSubtitlesError::Discard(error) => ImportError::Io(error),
        error => failed(error),
    })
}

/// Places the upgrade's new sidecars after the video is in place. A collision
/// with a sidecar of the old file replaces it, after a copy into the recycle
/// bin when one is set; a collision with any other file is skipped.
async fn place_upgrade_sidecars(
    context: &Context<'_>,
    pairs: Vec<(PathBuf, PathBuf)>,
    mut old_subtitles: crate::subtitles::SubtitleDiscard,
    old_relative: String,
    target_video: PathBuf,
) -> Result<
    (
        crate::subtitles::SubtitleDiscard,
        Vec<PathBuf>,
        Vec<PathBuf>,
    ),
    ImportError,
> {
    let bin = context.recycle_bin.clone();
    let use_hardlinks = context.use_hardlinks;
    tokio::task::spawn_blocking(move || {
        let (placed, skipped) = place_upgrade_sidecars_blocking(
            &pairs,
            &mut old_subtitles,
            &old_relative,
            &target_video,
            bin.as_deref(),
            use_hardlinks,
        )?;
        Ok((old_subtitles, placed, skipped))
    })
    .await
    .map_err(join_failed)?
}

fn place_upgrade_sidecars_blocking(
    pairs: &[(PathBuf, PathBuf)],
    old_subtitles: &mut crate::subtitles::SubtitleDiscard,
    old_relative: &str,
    target_video: &Path,
    bin: Option<&Path>,
    use_hardlinks: bool,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), ImportError> {
    let mut placed = Vec::new();
    let mut skipped = Vec::new();
    swap_failpoint("sidecars", target_video)?;
    for (source, destination) in pairs {
        if same_placement(source, destination) {
            placed.push(destination.clone());
            continue;
        }
        if destination.exists() {
            if old_subtitles.contains(destination) {
                if let Some(bin) = bin {
                    let name = destination.file_name().unwrap_or_default();
                    let relative = sibling_relative(old_relative, name);
                    swap_failpoint("sidecar_backup", target_video)?;
                    backup_to_bin(bin, destination, &relative)?;
                }
            } else {
                tracing::warn!(
                    source = %source.display(),
                    destination = %destination.display(),
                    "skipped sidecar because the destination already exists"
                );
                skipped.push(destination.clone());
                continue;
            }
        }
        swap_failpoint("sidecar", target_video)?;
        place_sidecar_over(source, destination, use_hardlinks)?;
        placed.push(destination.clone());
    }
    old_subtitles.retain_outside(&placed);
    Ok((placed, skipped))
}

/// Places `source` at `target`: a hardlink, or a copy when the filesystem
/// refuses one across devices.
pub fn place(source: &Path, target: &Path, use_hardlinks: bool) -> Result<Placement, ImportError> {
    if use_hardlinks {
        place_with(source, target, || std::fs::hard_link(source, target))
    } else {
        copy_into(source, target, None)
    }
}

/// Places the file, checking free space on the target folder only when a copy
/// is written: a hardlink takes no space of its own, and so does a rename.
#[allow(clippy::too_many_arguments)]
fn place_checked(
    source: &Path,
    target: &Path,
    target_dir: &Path,
    size: u64,
    use_hardlinks: bool,
    skip_free_space: bool,
    move_source: bool,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    if let Some(identity) = expected {
        identity.verify(source)?;
    }
    if move_source {
        return move_into(source, target, expected);
    }
    if !use_hardlinks {
        if !skip_free_space {
            check_free_space(target_dir, size)?;
        }
        return copy_into(source, target, expected);
    }
    match std::fs::hard_link(source, target) {
        Ok(()) => {
            if let Some(identity) = expected {
                verify_placed_entry(identity, target)?;
            }
            Ok(Placement {
                hardlinked: true,
                cross_device: false,
            })
        }
        Err(error) if is_cross_device(&error) => {
            tracing::warn!(
                source = %source.display(),
                target = %target.display(),
                "hardlink crosses filesystems; copying instead"
            );
            if !skip_free_space {
                check_free_space(target_dir, size)?;
            }
            copy_into(source, target, expected)
        }
        Err(error) => Err(ImportError::Io(error)),
    }
}

/// Whether a target already on disk is this source placed by an earlier
/// attempt whose database write did not finish. A foreign file of the same
/// size is not enough: the first bytes must match too.
fn same_placement(source: &Path, target: &Path) -> bool {
    if is_hardlink(source, target) {
        return true;
    }
    let (Ok(source_meta), Ok(target_meta)) = (std::fs::metadata(source), std::fs::metadata(target))
    else {
        return false;
    };
    if source_meta.len() != target_meta.len() {
        return false;
    }
    fn prefix(path: &Path) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(8192)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }
    match (prefix(source), prefix(target)) {
        (Ok(source), Ok(target)) => source == target,
        _ => false,
    }
}

#[cfg(unix)]
fn is_hardlink(source: &Path, target: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(source), std::fs::metadata(target)) {
        (Ok(source), Ok(target)) => source.dev() == target.dev() && source.ino() == target.ino(),
        _ => false,
    }
}

#[cfg(windows)]
fn is_hardlink(source: &Path, target: &Path) -> bool {
    same_file::is_same_file(source, target).unwrap_or(false)
}

fn place_with(
    source: &Path,
    target: &Path,
    hardlink: impl FnOnce() -> io::Result<()>,
) -> Result<Placement, ImportError> {
    match hardlink() {
        Ok(()) => Ok(Placement {
            hardlinked: true,
            cross_device: false,
        }),
        Err(error) if is_cross_device(&error) => {
            tracing::warn!(
                source = %source.display(),
                target = %target.display(),
                "hardlink crosses filesystems; copying instead"
            );
            copy_into(source, target, None)
        }
        Err(error) => Err(ImportError::Io(error)),
    }
}

/// Moves `source` to `target`: a rename, or a copy followed by removing the
/// source when the filesystems differ. Usenet clients keep the data in their
/// own folder and have no seeding duty, so the import takes the file.
fn move_into(
    source: &Path,
    target: &Path,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    if let Some(identity) = expected {
        identity.verify(source)?;
    }
    match std::fs::rename(source, target) {
        Ok(()) => {
            if let Some(identity) = expected {
                verify_placed_entry(identity, target)?;
            }
            Ok(Placement {
                hardlinked: false,
                cross_device: false,
            })
        }
        Err(error) if is_cross_device(&error) => {
            tracing::warn!(
                source = %source.display(),
                target = %target.display(),
                "move crosses filesystems; copying then removing the source"
            );
            copy_then_remove(source, target, |path| std::fs::remove_file(path), expected)
        }
        Err(error) => Err(ImportError::Io(error)),
    }
}

fn copy_then_remove(
    source: &Path,
    target: &Path,
    remove_source: impl FnOnce(&Path) -> io::Result<()>,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    copy_then_remove_with(
        source,
        target,
        remove_source,
        copy_file_with_identity,
        expected,
    )
}

fn copy_then_remove_with(
    source: &Path,
    target: &Path,
    remove_source: impl FnOnce(&Path) -> io::Result<()>,
    copy: impl FnOnce(&Path, &Path, Option<&SourceIdentity>) -> io::Result<()>,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    let placement = copy_into_with(source, target, copy, expected)?;
    if let Some(identity) = expected {
        identity.verify(source)?;
    }
    if let Err(error) = remove_source(source) {
        if let Err(cleanup) = remove_file_clearing_readonly(target)
            && cleanup.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(
                path = %target.display(),
                %cleanup,
                "could not remove the copied target after a failed source removal"
            );
        }
        return Err(ImportError::Failed(format!(
            "could not remove moved source {}: {error}",
            source.display()
        )));
    }
    Ok(placement)
}

fn copy_into(
    source: &Path,
    target: &Path,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    copy_into_with(source, target, copy_file_with_identity, expected)
}

/// Copies `source` into the temporary file `temp`, keeps the source
/// permissions on it, and flushes it to disk.
pub(crate) fn copy_file(source: &Path, temp: &Path) -> io::Result<()> {
    copy_file_with_identity(source, temp, None)
}

fn copy_file_with_identity(
    source: &Path,
    temp: &Path,
    expected: Option<&SourceIdentity>,
) -> io::Result<()> {
    let mut input = match expected {
        Some(identity) => identity.open(source)?,
        None => File::open(source)?,
    };
    let permissions = input.metadata()?.permissions();
    let mut output = OpenOptions::new().write(true).create_new(true).open(temp)?;
    io::copy(&mut input, &mut output)?;
    output.set_permissions(permissions)?;
    output.sync_all()?;
    Ok(())
}

fn copy_into_with(
    source: &Path,
    target: &Path,
    copy: impl FnOnce(&Path, &Path, Option<&SourceIdentity>) -> io::Result<()>,
    expected: Option<&SourceIdentity>,
) -> Result<Placement, ImportError> {
    if let Some(identity) = expected {
        identity.verify(source)?;
    }
    write_temp_file(target, |temp| copy(source, temp, expected)).map_err(ImportError::Io)?;
    Ok(Placement {
        hardlinked: false,
        cross_device: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
    use db::entities::{
        collections, download_clients, episodes, movies, quality_profiles, root_folders, seasons,
        shows,
    };
    use db::movies::{Metadata, NewMovie};
    use db::testing::temp_db;

    #[test]
    fn a_hardlink_shares_the_inode() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        let placement = place(&source, &target, true).unwrap();
        assert!(placement.hardlinked);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&source).unwrap().ino(),
                fs::metadata(&target).unwrap().ino()
            );
        }
        #[cfg(windows)]
        {
            assert!(same_file::is_same_file(&source, &target).unwrap());
        }
    }

    #[test]
    fn a_cross_device_hardlink_copies() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        let placement = place_with(&source, &target, || {
            Err(io::Error::from_raw_os_error(CROSS_DEVICE_ERROR))
        })
        .unwrap();
        assert!(!placement.hardlinked);
        assert!(placement.cross_device);
        assert_eq!(fs::read(&target).unwrap(), b"movie");
    }

    #[test]
    fn a_cross_device_move_copies_then_removes_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        let placement =
            copy_then_remove(&source, &target, |path| fs::remove_file(path), None).unwrap();
        assert!(placement.cross_device);
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"movie");
    }

    #[test]
    fn a_copy_removes_a_stale_temporary_file_and_leaves_only_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        fs::write(dir.path().join(".library.mkv.unseenarr.tmp"), b"partial").unwrap();

        let placement = place(&source, &target, false).unwrap();

        assert!(!placement.hardlinked);
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert_eq!(names(dir.path()), ["library.mkv", "release.mkv"]);
    }

    #[test]
    fn a_long_target_name_uses_a_temporary_file_that_fits_the_name_limit() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        fs::write(&source, b"movie").unwrap();
        let name = format!("{}.mkv", "a".repeat(244));
        let target = dir.path().join(&name);
        let temp = temp_path(&target).unwrap();
        let temp_name = temp.file_name().unwrap().to_string_lossy().into_owned();
        assert!(is_temp_file_name(&temp_name), "{temp_name}");
        #[cfg(windows)]
        assert!(temp_name.encode_utf16().count() <= 255, "{temp_name}");
        #[cfg(not(windows))]
        assert!(temp_name.len() <= 255, "{temp_name}");
        assert_ne!(temp_name, format!(".{name}.unseenarr.tmp"));
        fs::write(&temp, b"partial").unwrap();

        let placement = place(&source, &target, false).unwrap();

        assert!(!placement.hardlinked);
        assert!(!temp.exists());
        assert_eq!(fs::read(&target).unwrap(), b"movie");
    }

    #[test]
    fn a_cross_device_move_removes_a_stale_temporary_file_and_leaves_only_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        fs::write(dir.path().join(".library.mkv.unseenarr.tmp"), b"partial").unwrap();

        let placement =
            copy_then_remove(&source, &target, |path| fs::remove_file(path), None).unwrap();

        assert!(placement.cross_device);
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert_eq!(names(dir.path()), ["library.mkv"]);
    }

    fn set_read_only(path: &Path) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn a_folder_tree_with_read_only_files_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("old/sub");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("movie.mkv");
        fs::write(&file, b"movie").unwrap();
        set_read_only(&file);
        remove_dir_all_clearing_readonly(&dir.path().join("old")).unwrap();
        assert!(!dir.path().join("old").exists());
    }

    #[cfg(unix)]
    fn make_writable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(permissions.mode() | 0o200);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[cfg(windows)]
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "clears the Windows read-only attribute before removing the test folder"
    )]
    fn make_writable(path: &Path) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn temporary_file_name_boundaries() {
        assert!(is_temp_file_name(".movie.mkv.unseenarr.tmp"));
        assert!(is_temp_file_name(".a.unseenarr.tmp"));
        assert!(is_temp_file_name(
            ".unseenarr-0123456789abcdef.unseenarr.tmp"
        ));
        assert!(!is_temp_file_name(".unseenarr.tmp"));
        assert!(!is_temp_file_name("movie.mkv.unseenarr.tmp"));
        assert!(!is_temp_file_name(".movie.mkv.unseenarr.tmp.bak"));
        assert!(!is_temp_file_name(".movie.mkv.tmp"));
        assert!(!is_temp_file_name("..unseenarr.tmp"));
        assert!(!is_temp_file_name("...unseenarr.tmp"));
        assert!(!is_temp_file_name(""));
    }

    #[test]
    fn temporary_file_keys_fold_case_like_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let upper = dir.path().join(".Movie.mkv.unseenarr.tmp");
        let lower = dir.path().join(".movie.mkv.unseenarr.tmp");
        assert!(same_name("Movie.mkv", "movie.mkv"));
        assert_eq!(temp_key(&upper), temp_key(&lower));
    }

    #[test]
    fn a_second_writer_is_rejected_and_cleanup_skips_an_active_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("library.mkv");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let writer_target = target.clone();
        let handle = std::thread::spawn(move || {
            write_temp_file(&writer_target, |temp| {
                fs::write(temp, b"first")?;
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        });
        entered_rx.recv().unwrap();
        let temp = temp_path(&target).unwrap();
        assert!(temp.exists());

        let second = write_temp_file(&target, |temp| fs::write(temp, b"second")).unwrap_err();
        assert_eq!(second.kind(), io::ErrorKind::AlreadyExists, "{second}");
        remove_stale_temp_file(&temp);
        assert!(
            temp.exists(),
            "cleanup must not remove an active temporary file"
        );

        release_tx.send(()).unwrap();
        handle.join().unwrap().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");
    }

    #[test]
    fn a_writer_waits_for_a_cleanup_claim_to_release_the_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("library.mkv");
        let temp = temp_path(&target).unwrap();
        let claim = TempClaim::removing(&temp).unwrap();
        let writer_target = target.clone();
        let handle = std::thread::spawn(move || {
            write_temp_file(&writer_target, |temp| fs::write(temp, b"movie"))
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !handle.is_finished(),
            "a writer must wait while cleanup holds the temporary file"
        );
        drop(claim);
        handle.join().unwrap().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"movie");
    }

    #[test]
    fn a_read_only_source_copies_and_replaces_a_read_only_stale_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        set_read_only(&source);
        let temp = temp_path(&target).unwrap();
        fs::write(&temp, b"partial").unwrap();
        set_read_only(&temp);

        let placement = place(&source, &target, false).unwrap();

        assert!(!placement.hardlinked);
        assert!(!temp.exists());
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert!(fs::metadata(&target).unwrap().permissions().readonly());
        make_writable(&source);
        make_writable(&target);
    }

    #[test]
    fn a_failed_write_removes_a_read_only_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("library.mkv");
        let error = write_temp_file(&target, |temp| {
            fs::write(temp, b"partial")?;
            set_read_only(temp);
            Err(io::Error::other("interrupted"))
        })
        .unwrap_err();

        assert!(error.to_string().contains("interrupted"), "{error}");
        assert!(!temp_path(&target).unwrap().exists());
        assert!(!target.exists());
        write_temp_file(&target, |temp| fs::write(temp, b"done")).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"done");
    }

    #[test]
    fn a_cross_device_move_rolls_back_a_read_only_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        set_read_only(&source);
        let result = copy_then_remove(
            &source,
            &target,
            |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only")),
            None,
        );
        assert!(result.is_err());
        assert!(source.exists());
        assert!(!target.exists(), "rollback must remove a read-only target");

        let placement =
            copy_then_remove(&source, &target, |path| fs::remove_file(path), None).unwrap();
        assert!(placement.cross_device);
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        make_writable(&target);
    }

    #[cfg(windows)]
    #[test]
    fn a_temporary_path_fits_the_windows_limit_when_the_target_does() {
        use std::os::windows::ffi::OsStrExt;
        let mut dir = PathBuf::from("C:\\library");
        let mut index = 0;
        while dir.as_os_str().encode_wide().count() < 225 {
            dir.push(format!("folder-{index:02}"));
            index += 1;
        }
        let prefix = dir.as_os_str().encode_wide().count();
        let remaining = PATH_LIMIT - prefix - 1;
        let target = dir.join(format!("{}.mkv", "a".repeat(remaining - 4)));
        assert!(path_within_limits(&target), "target must fit");
        let temp = temp_path(&target).unwrap();
        assert!(
            path_within_limits(&temp),
            "temporary path must fit: {}",
            temp.display()
        );
        let temp_name = temp.file_name().unwrap().to_string_lossy();
        assert!(is_temp_file_name(&temp_name), "{temp_name}");
        assert_ne!(
            temp_name,
            format!(
                ".{}.unseenarr.tmp",
                target.file_name().unwrap().to_string_lossy()
            )
        );
    }

    #[test]
    fn an_interrupted_copy_leaves_no_partial_target_or_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();

        let error = copy_into_with(
            &source,
            &target,
            |_, temp, _| {
                fs::write(temp, b"part")?;
                assert!(!target.exists(), "the copy must not touch the final name");
                Err(io::Error::other("interrupted"))
            },
            None,
        )
        .unwrap_err();

        assert!(error.to_string().contains("interrupted"), "{error}");
        assert!(!target.exists());
        assert_eq!(names(dir.path()), ["release.mkv"]);
        assert_eq!(fs::read(&source).unwrap(), b"movie");

        copy_into(&source, &target, None).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert_eq!(names(dir.path()), ["library.mkv", "release.mkv"]);
    }

    #[test]
    fn an_interrupted_cross_device_move_keeps_the_source_and_leaves_no_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();

        let error = copy_then_remove_with(
            &source,
            &target,
            |path| fs::remove_file(path),
            |_, temp, _| {
                fs::write(temp, b"part")?;
                assert!(!target.exists(), "the move must not touch the final name");
                Err(io::Error::other("interrupted"))
            },
            None,
        )
        .unwrap_err();

        assert!(error.to_string().contains("interrupted"), "{error}");
        assert!(!target.exists());
        assert_eq!(names(dir.path()), ["release.mkv"]);
        assert_eq!(fs::read(&source).unwrap(), b"movie");

        copy_then_remove(&source, &target, |path| fs::remove_file(path), None).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert_eq!(names(dir.path()), ["library.mkv"]);
    }

    #[test]
    fn a_cross_device_move_rolls_back_when_source_removal_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        let result = copy_then_remove(
            &source,
            &target,
            |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only")),
            None,
        );
        let Err(ImportError::Failed(message)) = result else {
            panic!("expected a readable move failure");
        };
        assert!(message.contains(source.to_string_lossy().as_ref()));
        assert!(message.contains("read-only"));
        assert!(source.exists());
        assert!(!target.exists());
    }

    #[test]
    fn a_hardlink_does_not_need_free_space_but_a_copy_does() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        let linked = place_checked(
            &source,
            &target,
            dir.path(),
            u64::MAX,
            true,
            false,
            false,
            None,
        );
        assert!(linked.unwrap().hardlinked);
        let other = dir.path().join("copy.mkv");
        let copied = place_checked(
            &source,
            &other,
            dir.path(),
            u64::MAX,
            false,
            false,
            false,
            None,
        );
        assert!(matches!(copied, Err(ImportError::Invalid(_))));
        assert!(!other.exists());
    }

    #[test]
    fn the_library_file_survives_deleting_the_torrent_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release.mkv");
        let target = dir.path().join("library.mkv");
        fs::write(&source, b"movie").unwrap();
        let placement = place(&source, &target, true).unwrap();
        assert!(placement.hardlinked);
        // The client deletes the torrent and its data once seeding finishes.
        fs::remove_file(&source).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"movie");
    }

    #[test]
    fn a_sample_is_skipped_and_the_largest_video_wins() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Movie.2020.1080p.mkv"), b"small").unwrap();
        fs::write(dir.path().join("Movie.2020.2160p.mkv"), b"large-video").unwrap();
        fs::write(dir.path().join("movie.sample.mkv"), b"sample").unwrap();
        fs::create_dir(dir.path().join("Extras")).unwrap();
        fs::write(dir.path().join("Extras").join("bigger.mkv"), b"extra").unwrap();
        let found = find_source_video(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "Movie.2020.2160p.mkv");
    }

    #[test]
    fn a_target_over_the_windows_limit_is_refused() {
        let mut path = PathBuf::from("C:\\movies");
        for _ in 0..12 {
            path.push("a-rather-long-directory-name");
        }
        path.push("file.mkv");
        #[cfg(windows)]
        assert!(check_path(&path).is_err());
        #[cfg(unix)]
        assert!(check_path(&path).is_ok());
    }

    async fn seed(db: &DatabaseConnection, root: &Path, profiles: &[i32]) -> (i32, Vec<i32>) {
        let folder = root_folders::ActiveModel {
            path: Set(root.to_string_lossy().to_string()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        let movie = db::movies::create(
            db,
            NewMovie {
                metadata: Metadata {
                    tmdb_id: 603,
                    imdb_id: Some("tt0133093".into()),
                    title: "The Matrix".into(),
                    original_title: None,
                    original_language: Some("en".into()),
                    sort_title: "matrix".into(),
                    year: 1999,
                    overview: None,
                    runtime: Some(136),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: "The Matrix (1999)".into(),
                monitored: true,
                minimum_availability: "released".into(),
            },
            profiles,
            &[],
        )
        .await
        .unwrap();
        let ids = movie.profiles.iter().map(|profile| profile.id).collect();
        (movie.model.id, ids)
    }

    async fn quality_profile(db: &DatabaseConnection, name: &str) -> i32 {
        quality_profiles::ActiveModel {
            name: Set(name.into()),
            upgrade_allowed: Set(true),
            cutoff_quality_id: Set(31),
            items: Set(serde_json::json!([])),
            language: Set("english".into()),
            min_format_score: Set(0),
            cutoff_format_score: Set(0),
            min_upgrade_format_score: Set(0),
            trash_id: Set(None),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn add_download(
        db: &DatabaseConnection,
        movie_id: i32,
        profile_id: i32,
        quality_id: i32,
        content: &Path,
    ) -> i32 {
        let download = db::downloads::create(
            db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profile_id),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash".into(),
                release_title: "The.Matrix.1999.2160p.BluRay".into(),
                quality_id,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(db, download.id, &content.to_string_lossy())
            .await
            .unwrap();
        download.id
    }

    /// The context most import tests use: renaming on, so targets come
    /// from the naming template. Tests for the default (`rename_movies`
    /// off) build their own context or reset the flag.
    async fn context(db: &DatabaseConnection) -> Context<'_> {
        Context {
            db,
            naming: NamingConfig {
                rename_movies: true,
                rename_episodes: true,
                ..NamingConfig::default()
            },
            use_hardlinks: true,
            skip_free_space: true,
            recycle_bin: None,
            extra_file_extensions: parse_extensions("srt,ass,ssa,sub,idx"),
            locks: crate::grab::ProfileLocks::default(),
        }
    }

    /// Stores the plan an attempt writes before it moves `source` to `target`.
    async fn plan_move(db: &DatabaseConnection, download_id: i32, source: &Path, target: &Path) {
        let plan = serde_json::json!({ "files": [{
            "source": source.to_string_lossy(),
            "relative_path": target.file_name().unwrap().to_string_lossy(),
        }] });
        db::downloads::set_import_plan(db, download_id, Some(plan))
            .await
            .unwrap();
    }

    async fn sab_client(db: &DatabaseConnection) -> i32 {
        download_clients::ActiveModel {
            name: Set("SABnzbd".into()),
            kind: Set("sabnzbd".into()),
            url: Set("http://sab.local".into()),
            category: Set("unseenarr".into()),
            enabled: Set(true),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn a_usenet_download_is_moved_into_the_library() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_done".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let context = context(&db).await;

        let placed = import_with(&context, download.id).await.unwrap();

        let target = placed.target.unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert!(!source.exists(), "the usenet source is moved, not kept");

        // Running the import again finds the source gone, because the move
        // took it. The recorded file counts as placed, so the retry makes
        // no second file and no error. This is the crash window between
        // recording the file and marking the download imported.
        let again = import_with(&context, download.id).await.unwrap();
        assert!(again.already);
        assert_eq!(again.file_id, placed.file_id);
        assert_eq!(again.target.as_deref(), Some(target.as_path()));
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
    }

    #[tokio::test]
    async fn a_moved_usenet_retry_skips_a_managed_file_outside_the_movie_folder() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let outside_file = outside.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&outside_file, b"movie").unwrap();
        let file = db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: outside_file.to_string_lossy().to_string(),
                size: 5,
                quality_id: 7,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            }],
        )
        .await
        .unwrap()[0];
        db::movies::set_managed_file(&db, profiles[0], Some(file))
            .await
            .unwrap();
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_outside".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();

        let error = import_with(&context(&db).await, download.id)
            .await
            .unwrap_err();

        assert!(matches!(error, ImportError::NotFound(_)), "{error:?}");
        assert!(!error.to_string().contains("unsafe file path"), "{error}");
        assert!(outside_file.exists());
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].movie_profile_id, Some(profiles[0]));
    }

    #[test]
    fn only_a_missing_source_or_a_folder_without_videos_counts_as_moved() {
        assert!(
            ImportError::NotFound("the source /gone/movie.mkv does not exist".into())
                .source_gone_after_move()
        );
        assert!(
            ImportError::NoVideo("/done holds no movie video file".into()).source_gone_after_move()
        );
        assert!(
            !ImportError::Invalid("/notes.txt is not a movie video file".into())
                .source_gone_after_move()
        );
        assert!(
            !ImportError::Invalid("/odd is neither a file nor a directory".into())
                .source_gone_after_move()
        );
        assert!(
            !ImportError::Io(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
                .source_gone_after_move()
        );
        assert!(!ImportError::Failed("boom".into()).source_gone_after_move());
    }

    #[tokio::test]
    async fn a_usenet_folder_import_retry_counts_the_recorded_file() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let folder = downloads.path().join("The.Matrix.1999.1080p.BluRay");
        fs::create_dir(&folder).unwrap();
        let source = folder.join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_folder".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &folder.to_string_lossy())
            .await
            .unwrap();
        let context = context(&db).await;

        let placed = import_with(&context, download.id).await.unwrap();
        assert!(!source.exists(), "the usenet source is moved, not kept");
        assert!(folder.exists(), "the emptied folder is left behind");

        // The retry scan finds the folder holds no video, which the move
        // explains. The recorded file counts as placed.
        let again = import_with(&context, download.id).await.unwrap();
        assert!(again.already);
        assert_eq!(again.file_id, placed.file_id);
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
    }

    #[tokio::test]
    async fn a_moved_usenet_file_without_a_row_is_recorded_on_retry() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let release_title = "The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS";
        let source = downloads.path().join(format!("{release_title}.mkv"));
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_moved".into(),
                release_title: release_title.into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let ctx = context(&db).await;
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        fs::write(
            downloads.path().join(format!("{release_title}.en.srt")),
            b"english",
        )
        .unwrap();
        plan_move(&db, download.id, &source, &target).await;
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::rename(&source, &target).unwrap();

        let outcome = import_with(&ctx, download.id).await.unwrap();

        assert!(!outcome.already);
        assert_eq!(outcome.target.as_deref(), Some(target.as_path()));
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        let sidecar = target.with_file_name(format!(
            "{}.en.srt",
            target.file_stem().unwrap().to_string_lossy()
        ));
        assert_eq!(fs::read(&sidecar).unwrap(), b"english");
        let recorded = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].relative_path,
            sidecar.file_name().unwrap().to_string_lossy()
        );
        assert!(!source.exists());
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(outcome.file_id, Some(files[0].id));
        assert_eq!(files[0].scene_name.as_deref(), Some(release_title));
        assert_eq!(files[0].release_group.as_deref(), Some("SPARKS"));
        assert_eq!(files[0].edition.as_deref(), Some("Directors Cut"));
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.import_plan.is_none());
    }

    #[tokio::test]
    async fn a_moved_file_retry_fills_the_release_values_of_an_unmanaged_row() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let release_title = "The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS";
        let source = downloads.path().join(format!("{release_title}.mkv"));
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_moved_unmanaged".into(),
                release_title: release_title.into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let mut ctx = context(&db).await;
        ctx.recycle_bin = Some(bin_file);
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: target.file_name().unwrap().to_string_lossy().to_string(),
                size: 5,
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
        let dir = library.path().join("The Matrix (1999)");
        let old_relative = "The Matrix (1999) Bluray-720p.mkv";
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(old_relative), b"old movie").unwrap();
        let old_id = db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: old_relative.into(),
                size: 9,
                quality_id: 4,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            }],
        )
        .await
        .unwrap()[0];
        db::movies::set_managed_file(&db, profiles[0], Some(old_id))
            .await
            .unwrap();
        plan_move(&db, download.id, &source, &target).await;
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::rename(&source, &target).unwrap();

        let outcome = import_with(&ctx, download.id).await.unwrap();

        assert!(outcome.already);
        assert!(outcome.is_upgrade);
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains(old_relative),
            "{:?}",
            outcome.skipped
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 2);
        let promoted = files
            .iter()
            .find(|file| file.id == outcome.file_id.unwrap())
            .unwrap();
        assert_eq!(promoted.movie_profile_id, Some(profiles[0]));
        assert_eq!(promoted.scene_name.as_deref(), Some(release_title));
        assert_eq!(promoted.release_group.as_deref(), Some("SPARKS"));
        assert_eq!(promoted.edition.as_deref(), Some("Directors Cut"));
        assert_eq!(
            files
                .iter()
                .find(|file| file.id == old_id)
                .unwrap()
                .movie_profile_id,
            None
        );
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| row.data.contains(old_relative))
            .count();
        assert_eq!(carrying, 1, "the promote warning is in history once");
    }

    #[tokio::test]
    async fn an_import_with_a_missing_source_fills_the_release_values_of_an_unmanaged_row() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let release_title = "The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS";
        let source = downloads.path().join(format!("{release_title}.mkv"));
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "missing_source_unmanaged".into(),
                release_title: release_title.into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let mut ctx = context(&db).await;
        ctx.recycle_bin = Some(bin_file);
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::rename(&source, &target).unwrap();
        db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: target.file_name().unwrap().to_string_lossy().to_string(),
                size: 5,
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
        let dir = library.path().join("The Matrix (1999)");
        let old_relative = "The Matrix (1999) Bluray-720p.mkv";
        fs::write(dir.join(old_relative), b"old movie").unwrap();
        let old_id = db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: old_relative.into(),
                size: 9,
                quality_id: 4,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            }],
        )
        .await
        .unwrap()[0];
        db::movies::set_managed_file(&db, profiles[0], Some(old_id))
            .await
            .unwrap();

        let outcome = import_with(&ctx, download.id).await.unwrap();

        assert!(outcome.already);
        assert!(outcome.is_upgrade);
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains(old_relative),
            "{:?}",
            outcome.skipped
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 2);
        let promoted = files
            .iter()
            .find(|file| file.id == outcome.file_id.unwrap())
            .unwrap();
        assert_eq!(promoted.movie_profile_id, Some(profiles[0]));
        assert_eq!(promoted.scene_name.as_deref(), Some(release_title));
        assert_eq!(promoted.release_group.as_deref(), Some("SPARKS"));
        assert_eq!(promoted.edition.as_deref(), Some("Directors Cut"));
        assert_eq!(
            files
                .iter()
                .find(|file| file.id == old_id)
                .unwrap()
                .movie_profile_id,
            None
        );
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| row.data.contains(old_relative))
            .count();
        assert_eq!(carrying, 1, "the promote warning is in history once");
    }

    #[tokio::test]
    async fn an_import_at_an_unmanaged_target_checks_the_content_before_promoting() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let release_title = "The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS";
        let source = downloads.path().join(format!("{release_title}.mkv"));
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create_with_indexer_flags(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "unmanaged_target".into(),
                release_title: release_title.into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
            &[1],
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let mut ctx = context(&db).await;
        ctx.recycle_bin = Some(bin_file);
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"different movie").unwrap();
        let promoted_id = db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: target.file_name().unwrap().to_string_lossy().to_string(),
                size: 5,
                quality_id: 7,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: Some(vec![32]),
            }],
        )
        .await
        .unwrap()[0];
        let dir = library.path().join("The Matrix (1999)");
        let old_relative = "The Matrix (1999) Bluray-720p.mkv";
        fs::write(dir.join(old_relative), b"old movie").unwrap();
        let old_id = db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: old_relative.into(),
                size: 9,
                quality_id: 4,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            }],
        )
        .await
        .unwrap()[0];
        db::movies::set_managed_file(&db, profiles[0], Some(old_id))
            .await
            .unwrap();

        let error = import_with(&ctx, download.id).await.unwrap_err();

        assert!(error.to_string().contains("already exists"), "{error}");
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(
            files
                .iter()
                .find(|file| file.id == old_id)
                .unwrap()
                .movie_profile_id,
            Some(profiles[0])
        );
        assert_eq!(
            files
                .iter()
                .find(|file| file.id == promoted_id)
                .unwrap()
                .movie_profile_id,
            None
        );
        assert!(dir.join(old_relative).exists());
        assert_eq!(fs::read(&target).unwrap(), b"different movie");
        assert_eq!(fs::read(&source).unwrap(), b"movie");
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        assert!(!rows.iter().any(|row| row.data.contains(old_relative)));

        // Same length as the source, different contents: the comparison is
        // by content, not by size.
        fs::write(&target, b"other").unwrap();
        let error = import_with(&ctx, download.id).await.unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"other");
        assert_eq!(fs::read(&source).unwrap(), b"movie");
        assert_eq!(db::movies::files_of(&db, movie_id).await.unwrap().len(), 2);

        fs::write(&target, b"movie").unwrap();
        let outcome = import_with(&ctx, download.id).await.unwrap();

        assert!(outcome.already);
        assert!(outcome.is_upgrade);
        assert_eq!(outcome.file_id, Some(promoted_id));
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains(old_relative),
            "{:?}",
            outcome.skipped
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 2);
        let promoted = files.iter().find(|file| file.id == promoted_id).unwrap();
        assert_eq!(promoted.movie_profile_id, Some(profiles[0]));
        assert_eq!(promoted.scene_name.as_deref(), Some(release_title));
        assert_eq!(promoted.release_group.as_deref(), Some("SPARKS"));
        assert_eq!(promoted.edition.as_deref(), Some("Directors Cut"));
        assert_eq!(promoted.indexer_flags, Some(serde_json::json!([1])));
        assert_eq!(
            files
                .iter()
                .find(|file| file.id == old_id)
                .unwrap()
                .movie_profile_id,
            None
        );
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| row.data.contains(old_relative))
            .count();
        assert_eq!(carrying, 1, "the promote warning is in history once");
    }

    #[tokio::test]
    async fn a_missing_planned_movie_target_fails_and_keeps_the_plan() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let old_source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&old_source, b"old movie").unwrap();
        let old_download = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let missing_source = downloads.path().join("gone.mkv");
        let new_download = add_download(&db, movie_id, profiles[0], 7, &missing_source).await;
        let ctx = context(&db).await;

        let old = import_with(&ctx, old_download).await.unwrap();
        let old_target = old.target.expect("the old movie target");
        assert!(old_target.exists());
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let missing_relative = "The Matrix (1999) Bluray-2160p.mkv";
        assert!(
            !library
                .path()
                .join(&movie.model.folder_name)
                .join(missing_relative)
                .exists()
        );
        let plan = serde_json::json!({"files": [{
            "source": missing_source.to_string_lossy(),
            "relative_path": missing_relative,
        }]});
        db::downloads::set_import_plan(&db, new_download, Some(plan))
            .await
            .unwrap();

        let error = import_with(&ctx, new_download).await.unwrap_err();

        assert!(matches!(error, ImportError::NotFound(_)), "{error:?}");
        assert!(error.to_string().contains("planned file"), "{error}");
        let stored = db::downloads::find(&db, new_download)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.import_plan.is_some(), "the plan is kept");
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].id, old.file_id.unwrap());
        assert!(old_target.exists());
    }

    #[tokio::test]
    async fn a_failed_movie_record_write_does_not_lose_the_file() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_write_fail".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let ctx = context(&db).await;
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        db.execute_unprepared(
            "CREATE TRIGGER fail_movie_files BEFORE INSERT ON movie_files \
             BEGIN SELECT RAISE(ABORT, 'write failed'); END",
        )
        .await
        .unwrap();

        let error = import_with(&ctx, download.id).await.unwrap_err();

        assert!(error.to_string().contains("write failed"), "{error}");
        assert!(!source.exists(), "the move took the source");
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.import_plan.is_some(), "the planned target is kept");

        db.execute_unprepared("DROP TRIGGER fail_movie_files")
            .await
            .unwrap();
        let again = import_with(&ctx, download.id).await.unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(again.file_id, Some(files[0].id));
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.import_plan.is_none());
    }

    #[tokio::test]
    async fn a_failed_movie_plan_write_keeps_the_source() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_plan_fail".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let ctx = context(&db).await;
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        db.execute_unprepared(
            "CREATE TRIGGER fail_plan BEFORE UPDATE OF import_plan ON downloads \
             BEGIN SELECT RAISE(ABORT, 'plan write failed'); END",
        )
        .await
        .unwrap();

        let error = import_with(&ctx, download.id).await.unwrap_err();

        assert!(error.to_string().contains("plan write failed"), "{error}");
        assert!(source.exists(), "the source stays when the plan fails");
        assert!(!target.exists());

        db.execute_unprepared("DROP TRIGGER fail_plan")
            .await
            .unwrap();
        let outcome = import_with(&ctx, download.id).await.unwrap();
        assert_eq!(outcome.target.as_deref(), Some(target.as_path()));
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert!(!source.exists());
        assert_eq!(db::movies::files_of(&db, movie_id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_moved_usenet_folder_file_without_a_row_is_recorded_on_retry() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let folder = downloads.path().join("The.Matrix.1999.1080p.BluRay");
        fs::create_dir(&folder).unwrap();
        let source = folder.join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_folder_moved".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &folder.to_string_lossy())
            .await
            .unwrap();
        let ctx = context(&db).await;
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        plan_move(&db, download.id, &source, &target).await;
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::rename(&source, &target).unwrap();

        let outcome = import_with(&ctx, download.id).await.unwrap();

        assert_eq!(outcome.target.as_deref(), Some(target.as_path()));
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].movie_profile_id, Some(profiles[0]));
    }

    #[tokio::test]
    async fn an_unplanned_library_file_is_not_taken_for_the_download() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let folder = downloads.path().join("The.Matrix.1999.1080p.BluRay");
        fs::create_dir(&folder).unwrap();
        let source = folder.join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_folder_moved".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &folder.to_string_lossy())
            .await
            .unwrap();
        let ctx = context(&db).await;
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download.id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &ctx.naming,
            &movie.model,
            &stored,
            &source,
        ));
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::rename(&source, &target).unwrap();

        import_with(&ctx, download.id).await.unwrap_err();

        assert!(target.exists());
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert!(files.is_empty());
    }

    #[tokio::test]
    async fn an_unrelated_source_scan_error_does_not_count_the_recorded_file() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let client = sab_client(&db).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_bad_source".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let context = context(&db).await;

        let placed = import_with(&context, download.id).await.unwrap();
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].id, placed.file_id.unwrap());

        // The recorded file matches this download, but the scan now fails
        // for a reason a move does not explain. The retry must fail too.
        let not_video = downloads.path().join("notes.txt");
        fs::write(&not_video, b"notes").unwrap();
        db::downloads::set_content_path(&db, download.id, &not_video.to_string_lossy())
            .await
            .unwrap();
        let error = import_with(&context, download.id).await.unwrap_err();
        assert!(error.to_string().contains("not a movie video file"));

        // A path under a regular file fails the scan with an I/O error.
        let blocker = downloads.path().join("blocker");
        fs::write(&blocker, b"file").unwrap();
        let bad_path = blocker.join("The.Matrix.1999.1080p.BluRay.mkv");
        db::downloads::set_content_path(&db, download.id, &bad_path.to_string_lossy())
            .await
            .unwrap();
        let error = import_with(&context, download.id).await.unwrap_err();
        assert!(matches!(error, ImportError::Io(_)), "{error:?}");

        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn extensions_are_normalized() {
        assert_eq!(parse_extensions(" SRT, .ass,,srt "), ["srt", "ass"]);
    }

    #[test]
    fn a_sidecar_without_a_language_is_found() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Movie.2020.1080p.mkv"), b"movie").unwrap();
        fs::write(dir.path().join("Movie.2020.1080p.srt"), b"plain").unwrap();
        fs::write(dir.path().join("Movie.2020.1080p.en.srt"), b"english").unwrap();
        fs::write(dir.path().join("Movie.2020.1080p.nfo"), b"info").unwrap();
        let extensions = parse_extensions("srt,ass,ssa,sub,idx");

        let mut suffixes: Vec<String> = sidecars(dir.path(), "Movie.2020.1080p", &extensions)
            .unwrap()
            .into_iter()
            .map(|(_, suffix)| suffix)
            .collect();
        suffixes.sort();
        assert_eq!(suffixes, [".en.srt", ".srt"]);
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    fn sidecar_fixture(downloads: &Path) -> PathBuf {
        let source = downloads.join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        fs::write(
            downloads.join("The.Matrix.1999.1080p.BluRay.en.srt"),
            b"english",
        )
        .unwrap();
        fs::write(downloads.join("The.Matrix.1999.1080p.BluRay.nfo"), b"info").unwrap();
        fs::create_dir(downloads.join("Subs")).unwrap();
        fs::write(
            downloads
                .join("Subs")
                .join("The.Matrix.1999.1080p.BluRay.de.srt"),
            b"german",
        )
        .unwrap();
        source
    }

    #[tokio::test]
    async fn a_sidecar_subtitle_is_imported_with_the_video() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = sidecar_fixture(downloads.path());
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let context = context(&db).await;

        import_with(&context, download_id).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let video = names(&dir)
            .into_iter()
            .find(|name| name.ends_with(".mkv"))
            .unwrap();
        assert_eq!(video, "The Matrix (1999) Bluray-1080p.mkv");
        assert_eq!(
            names(&dir),
            [
                "The Matrix (1999) Bluray-1080p.en.srt",
                "The Matrix (1999) Bluray-1080p.mkv"
            ]
        );
        assert_eq!(
            fs::read(dir.join("The Matrix (1999) Bluray-1080p.en.srt")).unwrap(),
            b"english"
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        // The placed sidecar is recorded as a subtitle of the new file;
        // the .nfo next to the source is not a subtitle and stays unrecorded.
        let recorded = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].movie_file_id, Some(files[0].id));
        assert_eq!(recorded[0].language, "en");
        assert_eq!(recorded[0].kind, "normal");
        assert_eq!(
            recorded[0].relative_path,
            "The Matrix (1999) Bluray-1080p.en.srt"
        );
        assert_eq!(recorded[0].provider, None);
    }

    #[tokio::test]
    async fn a_sub_folder_movie_file_template_creates_the_folder_and_stores_the_full_path() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = sidecar_fixture(downloads.path());
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();

        let placed = import_with(&context, download_id).await.unwrap();

        let dir = library.path().join("The Matrix (1999)");
        let folder = dir.join("Bluray-1080p");
        let target = folder.join("The Matrix (1999).mkv");
        assert_eq!(placed.target.as_deref(), Some(target.as_path()));
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert_eq!(
            names(&folder),
            ["The Matrix (1999).en.srt", "The Matrix (1999).mkv"]
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, "Bluray-1080p/The Matrix (1999).mkv");
        let recorded = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].movie_file_id, Some(files[0].id));
        assert_eq!(
            recorded[0].relative_path,
            "Bluray-1080p/The Matrix (1999).en.srt"
        );

        let again = import_with(&context, download_id).await.unwrap();
        assert!(again.already);
        assert_eq!(again.file_id, placed.file_id);
        assert_eq!(names(&folder).len(), 2);
    }

    #[tokio::test]
    async fn a_sub_folder_template_reuses_the_existing_folder_case() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = sidecar_fixture(downloads.path());
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let dir = library.path().join("The Matrix (1999)");
        fs::create_dir_all(dir.join("Bluray-1080p")).unwrap();
        let mut context = context(&db).await;
        context.naming.movie_file = "bluray-1080p/{Movie Title} ({Release Year})".into();

        let placed = import_with(&context, download_id).await.unwrap();

        let folder = dir.join("Bluray-1080p");
        let target = folder.join("The Matrix (1999).mkv");
        assert_eq!(placed.target.as_deref(), Some(target.as_path()));
        assert_eq!(names(&dir), ["Bluray-1080p"]);
        assert_eq!(
            names(&folder),
            ["The Matrix (1999).en.srt", "The Matrix (1999).mkv"]
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files[0].relative_path, "Bluray-1080p/The Matrix (1999).mkv");
        let recorded = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        assert_eq!(
            recorded[0].relative_path,
            "Bluray-1080p/The Matrix (1999).en.srt"
        );
    }

    #[tokio::test]
    async fn a_sub_folder_import_cleans_stale_temporary_files_in_the_movie_and_target_folders() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let dir = library.path().join("The Matrix (1999)");
        let folder = dir.join("Bluray-1080p");
        fs::create_dir_all(&folder).unwrap();
        let root_stale = dir.join(".old.movie.unseenarr.tmp");
        let sub_stale = folder.join(".old.file.unseenarr.tmp");
        fs::write(&root_stale, b"partial").unwrap();
        fs::write(&sub_stale, b"partial").unwrap();
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();

        import_with(&context, download_id).await.unwrap();

        assert!(!root_stale.exists(), "the movie folder root is cleaned");
        assert!(!sub_stale.exists(), "the target sub-folder is cleaned");
        assert!(folder.join("The Matrix (1999).mkv").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlinked_sub_folder_outside_the_movie_folder_is_refused_before_writing() {
        use std::os::unix::fs::symlink;

        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = sidecar_fixture(downloads.path());
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let dir = library.path().join("The Matrix (1999)");
        fs::create_dir_all(&dir).unwrap();
        symlink(outside.path(), dir.join("Bluray-1080p")).unwrap();
        let stale = outside.path().join(".victim.unseenarr.tmp");
        fs::write(&stale, b"keep").unwrap();
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();

        let error = import_with(&context, download_id).await.unwrap_err();

        assert!(
            error.to_string().contains("outside the movie folder"),
            "{error}"
        );
        assert!(
            stale.exists(),
            "nothing outside the movie folder is removed"
        );
        assert_eq!(names(outside.path()), [".victim.unseenarr.tmp"]);
        assert!(source.exists(), "the source is untouched");
        assert!(
            db::movies::files_of(&db, movie_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stored_path_through_a_symlinked_sub_folder_is_refused_on_upgrade() {
        use std::os::unix::fs::symlink;

        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"new movie").unwrap();
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let dir = library.path().join("The Matrix (1999)");
        fs::create_dir_all(&dir).unwrap();
        symlink(outside.path(), dir.join("bluray-1080p")).unwrap();
        let outside_target = outside.path().join("The Matrix (1999).mkv");
        fs::write(&outside_target, b"old movie").unwrap();
        let file = db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: "bluray-1080p/The Matrix (1999).mkv".into(),
                size: 9,
                quality_id: 7,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            }],
        )
        .await
        .unwrap()[0];
        db::movies::set_managed_file(&db, profiles[0], Some(file))
            .await
            .unwrap();
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();

        let error = import_with(&context, download_id).await.unwrap_err();

        assert!(error.to_string().contains("unsafe file path"), "{error}");
        assert_eq!(fs::read(&outside_target).unwrap(), b"old movie");
        assert_eq!(names(outside.path()), ["The Matrix (1999).mkv"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_planned_movie_target_through_a_symlinked_sub_folder_is_refused() {
        use std::os::unix::fs::symlink;

        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let missing_source = downloads.path().join("gone.mkv");
        let download_id = add_download(&db, movie_id, profiles[0], 7, &missing_source).await;
        let dir = library.path().join("The Matrix (1999)");
        fs::create_dir_all(&dir).unwrap();
        symlink(outside.path(), dir.join("Bluray-1080p")).unwrap();
        let outside_target = outside.path().join("The Matrix (1999).mkv");
        fs::write(&outside_target, b"outside").unwrap();
        let plan = serde_json::json!({"files": [{
            "source": missing_source.to_string_lossy(),
            "relative_path": "Bluray-1080p/The Matrix (1999).mkv",
        }]});
        db::downloads::set_import_plan(&db, download_id, Some(plan))
            .await
            .unwrap();
        let context = context(&db).await;

        let error = import_with(&context, download_id).await.unwrap_err();

        assert!(error.to_string().contains("unsafe file path"), "{error}");
        assert_eq!(fs::read(&outside_target).unwrap(), b"outside");
        assert!(
            db::movies::files_of(&db, movie_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(windows)]
    #[test]
    fn relative_paths_split_on_backslashes_on_windows() {
        assert_eq!(
            relative_parts(r"Bluray-1080p\The Matrix (1999).mkv"),
            ("The Matrix (1999).mkv", r"Bluray-1080p")
        );
        assert_eq!(
            sibling_relative(
                r"Bluray-1080p\The Matrix (1999).mkv",
                std::ffi::OsStr::new("The Matrix (1999).en.srt")
            ),
            "Bluray-1080p/The Matrix (1999).en.srt"
        );
    }

    #[tokio::test]
    async fn a_sub_folder_movie_file_template_cannot_escape_the_movie_folder() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let mut context = context(&db).await;
        context.naming.movie_file = "../{Movie Title}/../../{Release Year}".into();

        let placed = import_with(&context, download_id).await.unwrap();

        let dir = library.path().join("The Matrix (1999)");
        let target = dir.join("The Matrix/1999.mkv");
        assert_eq!(placed.target.as_deref(), Some(target.as_path()));
        assert!(target.exists());
        assert!(!library.path().join("1999.mkv").exists());
    }

    #[tokio::test]
    async fn a_moved_movie_import_retry_in_a_sub_folder_records_the_file_and_sidecar() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let client = sab_client(&db).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: "SABnzbd_nzo_sub_folder_retry".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();
        db.execute_unprepared(
            "CREATE TRIGGER fail_movie_files BEFORE INSERT ON movie_files \
             BEGIN SELECT RAISE(ABORT, 'write failed'); END",
        )
        .await
        .unwrap();

        let error = import_with(&context, download.id).await.unwrap_err();
        assert!(error.to_string().contains("write failed"), "{error}");
        assert!(!source.exists(), "the move took the source");
        let dir = library.path().join("The Matrix (1999)");
        let folder = dir.join("Bluray-1080p");
        let target = folder.join("The Matrix (1999).mkv");
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        fs::write(
            downloads.path().join("The.Matrix.1999.1080p.BluRay.en.srt"),
            b"english",
        )
        .unwrap();

        db.execute_unprepared("DROP TRIGGER fail_movie_files")
            .await
            .unwrap();
        let outcome = import_with(&context, download.id).await.unwrap();
        assert_eq!(outcome.target.as_deref(), Some(target.as_path()));
        assert_eq!(
            fs::read(folder.join("The Matrix (1999).en.srt")).unwrap(),
            b"english"
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, "Bluray-1080p/The Matrix (1999).mkv");
        let recorded = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].relative_path,
            "Bluray-1080p/The Matrix (1999).en.srt"
        );
    }

    #[tokio::test]
    async fn with_rename_off_the_imported_file_keeps_its_original_name() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = sidecar_fixture(downloads.path());
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        // The default naming config has `rename_movies` off.
        let mut context = context(&db).await;
        context.naming.rename_movies = false;

        let placed = import_with(&context, download_id).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        assert_eq!(
            placed.target.as_deref(),
            Some(dir.join("The.Matrix.1999.1080p.BluRay.mkv").as_path())
        );
        // The sidecar follows the kept name and keeps its language suffix.
        assert_eq!(
            names(&dir),
            [
                "The.Matrix.1999.1080p.BluRay.en.srt",
                "The.Matrix.1999.1080p.BluRay.mkv"
            ]
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, "The.Matrix.1999.1080p.BluRay.mkv");

        // A retry finds the recorded file at the kept name.
        let again = import_with(&context, download_id).await.unwrap();
        assert!(again.already);
        assert_eq!(again.file_id, placed.file_id);
    }

    #[tokio::test]
    async fn no_extension_imports_no_sidecar() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = sidecar_fixture(downloads.path());
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let mut context = context(&db).await;
        context.extra_file_extensions = Vec::new();

        import_with(&context, download_id).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        assert_eq!(names(&dir), ["The Matrix (1999) Bluray-1080p.mkv"]);
    }

    #[tokio::test]
    async fn a_same_name_movie_upgrade_in_a_sub_folder_replaces_the_file_and_sidecars() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_stem = "The.Matrix.1999.1080p.BluRay";
        let old_source = old_downloads.path().join(format!("{old_stem}.mkv"));
        fs::write(&old_source, b"old movie").unwrap();
        fs::write(
            old_downloads.path().join(format!("{old_stem}.en.srt")),
            b"old en",
        )
        .unwrap();
        fs::write(
            old_downloads.path().join(format!("{old_stem}.fr.srt")),
            b"old fr",
        )
        .unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();
        context.recycle_bin = Some(bin.path().to_path_buf());
        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let folder = dir.join("Bluray-1080p");
        let target = folder.join("The Matrix (1999).mkv");
        assert_eq!(fs::read(&target).unwrap(), b"old movie");
        let old_file = db::movies::files_of(&db, movie_id).await.unwrap()[0].clone();

        let new_stem = "The.Matrix.1999.1080p.BluRay.REPACK";
        let new_source = new_downloads.path().join(format!("{new_stem}.mkv"));
        fs::write(&new_source, b"new movie").unwrap();
        fs::write(
            new_downloads.path().join(format!("{new_stem}.en.srt")),
            b"new en",
        )
        .unwrap();
        fs::write(
            new_downloads.path().join(format!("{new_stem}.de.srt")),
            b"new de",
        )
        .unwrap();
        let two = add_download(&db, movie_id, profiles[0], 7, &new_source).await;
        import_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new movie");
        assert_eq!(
            names(&folder),
            [
                "The Matrix (1999).de.srt",
                "The Matrix (1999).en.srt",
                "The Matrix (1999).mkv"
            ]
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_ne!(files[0].id, old_file.id);
        assert_eq!(files[0].relative_path, "Bluray-1080p/The Matrix (1999).mkv");
        let rows = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        let mut paths: Vec<&str> = rows.iter().map(|row| row.relative_path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                "Bluray-1080p/The Matrix (1999).de.srt",
                "Bluray-1080p/The Matrix (1999).en.srt"
            ]
        );
        assert!(
            rows.iter()
                .all(|row| row.movie_file_id == Some(files[0].id))
        );
        for old in [b"old movie".as_slice(), b"old en", b"old fr"] {
            assert!(bin_has_bytes(bin.path(), old));
        }
    }

    #[tokio::test]
    async fn a_higher_quality_movie_upgrade_in_a_sub_folder_removes_the_old_file() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_stem = "The.Matrix.1999.1080p.BluRay";
        let old_source = downloads.path().join(format!("{old_stem}.mkv"));
        fs::write(&old_source, b"old movie").unwrap();
        fs::write(
            downloads.path().join(format!("{old_stem}.en.srt")),
            b"old en",
        )
        .unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let new_stem = "The.Matrix.1999.2160p.BluRay";
        let new_source = downloads.path().join(format!("{new_stem}.mkv"));
        fs::write(&new_source, b"new movie").unwrap();
        fs::write(
            downloads.path().join(format!("{new_stem}.en.srt")),
            b"new en",
        )
        .unwrap();
        let two = add_download(&db, movie_id, profiles[0], 19, &new_source).await;
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();

        import_with(&context, one).await.unwrap();
        import_with(&context, two).await.unwrap();

        let dir = library.path().join("The Matrix (1999)");
        assert!(!dir.join("Bluray-1080p/The Matrix (1999).mkv").exists());
        assert!(!dir.join("Bluray-1080p/The Matrix (1999).en.srt").exists());
        assert!(
            !dir.join("Bluray-1080p").exists(),
            "the empty old sub-folder is pruned"
        );
        let target = dir.join("Bluray-2160p/The Matrix (1999).mkv");
        assert_eq!(fs::read(&target).unwrap(), b"new movie");
        assert_eq!(
            fs::read(dir.join("Bluray-2160p/The Matrix (1999).en.srt")).unwrap(),
            b"new en"
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, "Bluray-2160p/The Matrix (1999).mkv");
        let rows = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        let paths: Vec<&str> = rows.iter().map(|row| row.relative_path.as_str()).collect();
        assert_eq!(paths, ["Bluray-2160p/The Matrix (1999).en.srt"]);
    }

    #[tokio::test]
    async fn a_failed_movie_discard_in_a_sub_folder_keeps_the_replaced_file_and_folder() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_stem = "The.Matrix.1999.1080p.BluRay";
        let old_source = downloads.path().join(format!("{old_stem}.mkv"));
        fs::write(&old_source, b"old movie").unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.naming.movie_file = "{Quality Full}/{Movie Title} ({Release Year})".into();
        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let old_relative = "Bluray-1080p/The Matrix (1999).mkv";
        assert_eq!(fs::read(dir.join(old_relative)).unwrap(), b"old movie");
        let old_id = db::movies::files_of(&db, movie_id).await.unwrap()[0].id;

        let new_stem = "The.Matrix.1999.2160p.BluRay";
        let new_source = downloads.path().join(format!("{new_stem}.mkv"));
        fs::write(&new_source, b"new movie").unwrap();
        let two = add_download(&db, movie_id, profiles[0], 19, &new_source).await;
        context.recycle_bin = Some(bin_file);
        let outcome = import_with(&context, two).await.unwrap();

        assert!(outcome.is_upgrade);
        assert!(outcome.file_id.is_some());
        assert!(outcome.deleted_files.is_empty());
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains(old_relative)
                && outcome.skipped[0].contains("could not remove the replaced file"),
            "{:?}",
            outcome.skipped
        );
        assert_eq!(fs::read(dir.join(old_relative)).unwrap(), b"old movie");
        assert!(
            dir.join("Bluray-1080p").exists(),
            "the kept file's sub-folder is not pruned"
        );
        assert_eq!(
            fs::read(dir.join("Bluray-2160p/The Matrix (1999).mkv")).unwrap(),
            b"new movie"
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 2);
        let old = files.iter().find(|file| file.id == old_id).unwrap();
        assert_eq!(old.movie_profile_id, None);
        assert_eq!(old.relative_path, old_relative);
        let new = files
            .iter()
            .find(|file| file.id == outcome.file_id.unwrap())
            .unwrap();
        assert_eq!(new.movie_profile_id, Some(profiles[0]));
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| {
                row.event == "imported"
                    && row.data.contains("could not remove the replaced file")
                    && row.data.contains(old_relative)
            })
            .count();
        assert_eq!(carrying, 1, "the warning appears in one history row");
    }

    #[tokio::test]
    async fn an_upgrade_removes_the_old_sidecars() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&old_source, b"hd").unwrap();
        fs::write(
            downloads.path().join("The.Matrix.1999.1080p.BluRay.en.srt"),
            b"old",
        )
        .unwrap();
        fs::write(
            downloads.path().join("The.Matrix.1999.1080p.BluRay.en.ass"),
            b"old alt",
        )
        .unwrap();
        let new_source = downloads.path().join("The.Matrix.1999.2160p.BluRay.mkv");
        fs::write(&new_source, b"uhd").unwrap();
        fs::write(
            downloads.path().join("The.Matrix.1999.2160p.BluRay.en.srt"),
            b"new",
        )
        .unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let two = add_download(&db, movie_id, profiles[0], 19, &new_source).await;
        let context = context(&db).await;

        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        fs::write(
            dir.join("The Matrix (1999) Bluray-1080p.fr.srt"),
            b"hand placed",
        )
        .unwrap();
        import_with(&context, two).await.unwrap();
        assert_eq!(
            names(&dir),
            [
                "The Matrix (1999) Bluray-1080p.fr.srt",
                "The Matrix (1999) Bluray-2160p.en.srt",
                "The Matrix (1999) Bluray-2160p.mkv"
            ]
        );
    }

    #[test]
    fn a_colliding_sidecar_is_preserved_and_reported() {
        let downloads = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let source = sidecar_fixture(downloads.path());
        let target = library.path().join("Movie.mkv");
        let collision = library.path().join("Movie.en.srt");
        fs::write(&collision, b"foreign").unwrap();
        let (placed, skipped) = import_sidecars(&source, &target, &["srt".into()], false).unwrap();
        assert!(placed.is_empty());
        assert_eq!(skipped, std::slice::from_ref(&collision));
        assert_eq!(fs::read(collision).unwrap(), b"foreign");
    }

    #[tokio::test]
    async fn an_orphaned_target_is_recorded_instead_of_refused() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let context = context(&db).await;

        let placed = import_with(&context, download_id).await.unwrap();
        db::movies::delete_file(&db, placed.file_id.unwrap())
            .await
            .unwrap();

        let retry = import_with(&context, download_id).await.unwrap();
        assert!(!retry.already);
        assert_eq!(retry.target, placed.target);
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        let count = fs::read_dir(library.path().join("The Matrix (1999)"))
            .unwrap()
            .count();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn a_copy_import_removes_a_stale_temporary_file_and_succeeds() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let mut context = context(&db).await;
        context.use_hardlinks = false;
        let movie = db::movies::find(&db, movie_id).await.unwrap().unwrap();
        let stored = db::downloads::find(&db, download_id)
            .await
            .unwrap()
            .unwrap();
        let target = library.path().join("The Matrix (1999)").join(target_name(
            &context.naming,
            &movie.model,
            &stored,
            &source,
        ));
        let dir = target.parent().unwrap().to_path_buf();
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join(format!(
            ".{}.unseenarr.tmp",
            target.file_name().unwrap().to_string_lossy()
        ));
        fs::write(&stale, b"partial").unwrap();
        let foreign_hidden = dir.join(".something.tmp");
        fs::write(&foreign_hidden, b"user file").unwrap();
        let foreign_import = dir.join(".name.123.import.tmp");
        fs::write(&foreign_import, b"another program's temp").unwrap();

        let placed = import_with(&context, download_id).await.unwrap();

        assert!(!stale.exists());
        assert_eq!(placed.target.as_deref(), Some(target.as_path()));
        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert_eq!(fs::read(&foreign_hidden).unwrap(), b"user file");
        assert_eq!(
            fs::read(&foreign_import).unwrap(),
            b"another program's temp"
        );
        assert_eq!(
            names(&dir),
            [
                ".name.123.import.tmp",
                ".something.tmp",
                target.file_name().unwrap().to_str().unwrap()
            ]
        );
        assert_eq!(db::movies::files_of(&db, movie_id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_second_import_adds_no_file() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download_id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let context = context(&db).await;

        let first = import_with(&context, download_id).await.unwrap();
        let second = import_with(&context, download_id).await.unwrap();
        assert!(!first.already);
        assert!(second.already);
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        let count = fs::read_dir(library.path().join("The Matrix (1999)"))
            .unwrap()
            .count();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn an_existing_target_fails_instead_of_overwriting() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let second = quality_profile(&db, "Second").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let movie = db::movies::add_profile(&db, movie_id, second)
            .await
            .unwrap();
        let second_profile = movie
            .profiles
            .iter()
            .find(|profile| profile.id != profiles[0])
            .unwrap()
            .id;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let two = add_download(&db, movie_id, second_profile, 7, &source).await;
        let context = context(&db).await;

        import_with(&context, one).await.unwrap();
        let error = import_with(&context, two).await.unwrap_err();
        assert!(error.to_string().contains("already"));
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
    }

    #[tokio::test]
    async fn a_second_profile_keeps_the_first_file() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let second = quality_profile(&db, "Second").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let movie = db::movies::add_profile(&db, movie_id, second)
            .await
            .unwrap();
        let second_profile = movie
            .profiles
            .iter()
            .find(|profile| profile.id != profiles[0])
            .unwrap()
            .id;
        let source_1080 = downloads.path().join("The.Matrix.1999.1080p.mkv");
        let source_2160 = downloads.path().join("The.Matrix.1999.2160p.mkv");
        fs::write(&source_1080, b"hd").unwrap();
        fs::write(&source_2160, b"uhd").unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &source_1080).await;
        let two = add_download(&db, movie_id, second_profile, 19, &source_2160).await;
        let context = context(&db).await;

        import_with(&context, one).await.unwrap();
        import_with(&context, two).await.unwrap();
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 2);
        let dir = library.path().join("The Matrix (1999)");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert!(files.iter().all(|file| file.movie_profile_id.is_some()));
    }

    #[tokio::test]
    async fn imported_file_name_and_languages_use_the_release_facts() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let collection = collections::ActiveModel {
            tmdb_id: Set(2344),
            title: Set("The Matrix Collection".into()),
            sort_title: Set("matrix collection".into()),
            monitored: Set(false),
            minimum_availability: Set("released".into()),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let stored = movies::Entity::find_by_id(movie_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let mut stored: movies::ActiveModel = stored.into();
        stored.collection_id = Set(Some(collection.id));
        stored.update(&db).await.unwrap();
        let format = |name: &str, include: bool| db::custom_formats::Values {
            name: name.to_owned(),
            media_kind: db::custom_formats::MOVIE.to_owned(),
            include_when_renaming: include,
            specifications: serde_json::json!([
                {
                    "name": "x264",
                    "implementation": "ReleaseTitleSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "value", "value": "x264" }]
                }
            ]),
            trash_id: None,
            trash_synced: false,
        };
        db::custom_formats::create(&db, format("x264 Match", true))
            .await
            .unwrap();
        db::custom_formats::create(&db, format("Hidden", false))
            .await
            .unwrap();
        let release_title =
            "The.Matrix.1999.FRENCH.Directors.Cut.1080p.BluRay.x264.DTS.5.1.HDR10.3D.PROPER-GROUP";
        let source = downloads.path().join(format!("{release_title}.mkv"));
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "facts".into(),
                release_title: release_title.to_owned(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();
        let mut context = context(&db).await;
        context.naming.movie_file = "{Movie Collection} {Edition Tags} {Release Group} {MediaInfo Simple} {MediaInfo AudioChannels} {MediaInfo VideoDynamicRangeType} {MediaInfo 3D} {Custom Formats} {Quality Full}".into();

        let placed = import_with(&context, download.id).await.unwrap();

        let target = placed.target.unwrap();
        assert_eq!(
            target.file_name().unwrap().to_string_lossy(),
            "The Matrix Collection Directors Cut GROUP x264 DTS 5.1 HDR10 3D x264 Match Bluray-1080p Proper.mkv"
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].languages, Some(serde_json::json!(["fr"])));
    }

    #[tokio::test]
    async fn an_imported_file_keeps_the_release_name_group_and_edition() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let release_title = "The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS";
        let source = downloads.path().join(format!("{release_title}.mkv"));
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "fields".into(),
                release_title: release_title.to_owned(),
                quality_id: 7,
                custom_format_score: 0,
                size: 8_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();

        import_with(&context(&db).await, download.id).await.unwrap();

        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].scene_name.as_deref(), Some(release_title));
        assert_eq!(files[0].release_group.as_deref(), Some("SPARKS"));
        assert_eq!(files[0].edition.as_deref(), Some("Directors Cut"));
    }

    #[tokio::test]
    async fn an_imported_file_stores_the_trimmed_release_name() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let release_title = "  The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS  ";
        let source = downloads
            .path()
            .join("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "trimmed".into(),
                release_title: release_title.to_owned(),
                quality_id: 7,
                custom_format_score: 0,
                size: 8_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();

        import_with(&context(&db).await, download.id).await.unwrap();

        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[0].scene_name.as_deref(),
            Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS")
        );
        assert_eq!(files[0].release_group.as_deref(), Some("SPARKS"));
        assert_eq!(files[0].edition.as_deref(), Some("Directors Cut"));
    }

    #[tokio::test]
    async fn an_imported_file_with_a_blank_release_title_uses_the_source_file_stem() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[profile]).await;
        let release_title = "The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS";
        let source = downloads.path().join(format!("{release_title}.mkv"));
        fs::write(&source, b"movie").unwrap();
        let download = db::downloads::create(
            &db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profiles[0]),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "blank".into(),
                release_title: " \t ".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 8_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&db, download.id, &source.to_string_lossy())
            .await
            .unwrap();

        import_with(&context(&db).await, download.id).await.unwrap();

        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].scene_name.as_deref(), Some(release_title));
        assert_eq!(files[0].release_group.as_deref(), Some("SPARKS"));
        assert_eq!(files[0].edition.as_deref(), Some("Directors Cut"));
    }

    #[tokio::test]
    async fn a_fetch_after_import_stops_when_shutdown_begins() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (db, _dir) = temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let handle = spawn_fetch_after_import(&state, "movie", 1, move |_state| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            flag.store(true, Ordering::SeqCst);
            Err("fetch finished".to_owned())
        });
        state.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("fetch task must stop promptly on shutdown")
            .unwrap();
        assert!(!finished.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_fetch_after_import_never_starts_once_shutdown_has_begun() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (db, _dir) = temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        state.shutdown.cancel();
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let handle = spawn_fetch_after_import(&state, "show", 1, move |_state| async move {
            flag.store(true, Ordering::SeqCst);
            Err("fetch finished".to_owned())
        });
        handle.await.unwrap();
        assert!(!started.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn an_upgrade_never_removes_a_file_outside_the_movie_folder() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let other = outside.path().join("other.mkv");
        fs::write(&other, b"not ours").unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: other.to_string_lossy().replace('\\', "/"),
                size: 8,
                quality_id: 4,
                scene_name: None,
                release_group: None,
                edition: None,
                languages: Vec::new(),
                indexer_flags: None,
            }],
        )
        .await
        .unwrap();
        let file = db::movies::files_of(&db, movie_id).await.unwrap()[0].id;
        db::movies::set_managed_file(&db, profiles[0], Some(file))
            .await
            .unwrap();
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"new").unwrap();
        let id = add_download(&db, movie_id, profiles[0], 7, &source).await;
        import_with(&context(&db).await, id).await.unwrap();
        assert!(other.exists());
    }

    #[test]
    fn a_stored_folder_name_cannot_leave_the_root() {
        assert!(library_dir("/m", "Dune (2021)").is_ok());
        for bad in ["..", "../other", "/etc", ""] {
            assert!(library_dir("/m", bad).is_err(), "{bad}");
        }
    }

    fn contains_file(dir: &Path, name: &str) -> bool {
        fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    contains_file(&path, name)
                } else {
                    path.file_name().and_then(|entry| entry.to_str()) == Some(name)
                }
            })
        })
    }

    #[tokio::test]
    async fn an_upgrade_discards_provider_subtitles_and_leaves_other_files() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&old_source, b"hd").unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let old_file = db::movies::files_of(&db, movie_id).await.unwrap()[0].clone();
        let old_provider = "The Matrix (1999) Bluray-1080p.es.srt";
        fs::write(dir.join(old_provider), b"provider").unwrap();
        db::subtitles::insert_provider(
            &db,
            db::subtitles::Downloaded {
                target: db::subtitles::Target::MovieFile(old_file.id),
                language: "es".into(),
                kind: unseenarr_core::subtitle::Kind::Normal,
                relative_path: old_provider.into(),
                provider: "opensubtitles".into(),
                provider_id: "1".into(),
                score: 70,
            },
        )
        .await
        .unwrap();

        fs::write(dir.join("Other.mkv"), b"other").unwrap();
        fs::write(dir.join("Other.en.srt"), b"other subtitle").unwrap();
        let other_id = db::movies::adopt_files(
            &db,
            movie_id,
            &[db::movies::NewFile {
                relative_path: "Other.mkv".into(),
                size: 5,
                quality_id: 4,
                languages: Vec::new(),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            }],
        )
        .await
        .unwrap()[0];
        db::subtitles::insert_provider(
            &db,
            db::subtitles::Downloaded {
                target: db::subtitles::Target::MovieFile(other_id),
                language: "en".into(),
                kind: unseenarr_core::subtitle::Kind::Normal,
                relative_path: "Other.en.srt".into(),
                provider: "opensubtitles".into(),
                provider_id: "2".into(),
                score: 70,
            },
        )
        .await
        .unwrap();

        let new_source = downloads.path().join("The.Matrix.1999.2160p.BluRay.mkv");
        fs::write(&new_source, b"uhd").unwrap();
        let two = add_download(&db, movie_id, profiles[0], 19, &new_source).await;
        import_with(&context, two).await.unwrap();

        for name in ["The Matrix (1999) Bluray-1080p.mkv", old_provider] {
            assert!(!dir.join(name).exists(), "{name} should leave the folder");
            assert!(
                contains_file(bin.path(), name),
                "{name} should be in the recycle bin"
            );
        }
        assert!(dir.join("The Matrix (1999) Bluray-2160p.mkv").exists());
        assert!(dir.join("Other.mkv").exists());
        assert!(dir.join("Other.en.srt").exists());
        let rows = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        let paths: Vec<&str> = rows.iter().map(|row| row.relative_path.as_str()).collect();
        assert_eq!(paths, ["Other.en.srt"]);
    }

    fn bin_has_bytes(dir: &Path, expected: &[u8]) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if bin_has_bytes(&path, expected) {
                    return true;
                }
            } else if fs::read(&path).is_ok_and(|bytes| bytes == expected) {
                return true;
            }
        }
        false
    }

    async fn seed_show(db: &DatabaseConnection, root: &Path) -> (i32, Vec<i32>, i32) {
        let folder = root_folders::ActiveModel {
            path: Set(root.to_string_lossy().to_string()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        let show = shows::ActiveModel {
            tvdb_id: Set(Some(78804)),
            tmdb_id: Set(Some(1399)),
            imdb_id: Set(Some("tt0944947".into())),
            metadata_provider: Set("tvdb".into()),
            title: Set("Example Show".into()),
            original_title: Set(None),
            sort_title: Set("example show".into()),
            year: Set(2026),
            overview: Set(None),
            runtime: Set(Some(60)),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            network: Set(None),
            poster_path: Set(None),
            season_folder: Set(true),
            root_folder_id: Set(folder.id),
            folder_name: Set("Example Show".into()),
            monitored: Set(true),
            monitor_new_items: Set("all".into()),
            refreshed_at: Set(None),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        seasons::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(db)
        .await
        .unwrap();
        let mut episode_ids = Vec::new();
        for number in 1..=3 {
            let episode = episodes::ActiveModel {
                show_id: Set(show.id),
                season_number: Set(1),
                episode_number: Set(number),
                title: Set(format!("Episode {number}")),
                air_date: Set(Some(format!("2026-01-{number:02}"))),
                runtime: Set(Some(60)),
                monitored: Set(true),
                added_at: Set(db::now()),
                updated_at: Set(db::now()),
                ..Default::default()
            }
            .insert(db)
            .await
            .unwrap();
            episode_ids.push(episode.id);
        }
        let profiles = db::profiles::list_for_kind(db, db::profiles::SHOW)
            .await
            .unwrap();
        let quality_profile_id = profiles
            .iter()
            .find(|profile| profile.name == "Any")
            .or_else(|| profiles.first())
            .expect("a show quality profile")
            .id;
        let link = db::shows::add_profile(db, show.id, quality_profile_id)
            .await
            .unwrap();
        (show.id, episode_ids, link.id)
    }

    async fn show_download(
        db: &DatabaseConnection,
        show_id: i32,
        profile_id: i32,
        episode_ids: Vec<i32>,
        title: &str,
        client: Option<i32>,
        content: &Path,
    ) -> i32 {
        let download = db::downloads::create_for_show(
            db,
            db::downloads::NewShowDownload {
                show_profile_id: Some(profile_id),
                show_id,
                episode_ids,
                indexer_id: None,
                download_client_id: client,
                client_download_id: format!("hash-{title}"),
                release_title: title.into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 11,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(db, download.id, &content.to_string_lossy())
            .await
            .unwrap();
        download.id
    }

    async fn movie_sab_download(
        db: &DatabaseConnection,
        movie_id: i32,
        profile_id: i32,
        client: i32,
        quality_id: i32,
        title: &str,
        content: &Path,
    ) -> i32 {
        let download = db::downloads::create(
            db,
            db::downloads::NewDownload {
                movie_id,
                movie_profile_id: Some(profile_id),
                indexer_id: None,
                download_client_id: Some(client),
                client_download_id: format!("SABnzbd_{}_{}", title, content.display()),
                release_title: title.into(),
                quality_id,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(db, download.id, &content.to_string_lossy())
            .await
            .unwrap();
        download.id
    }

    #[tokio::test]
    async fn a_usenet_same_name_movie_upgrade_moves_the_new_file_and_recycles_the_old_one() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let client = sab_client(&db).await;
        let old_source = old_downloads
            .path()
            .join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&old_source, b"old movie").unwrap();
        let new_source = new_downloads
            .path()
            .join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&new_source, b"new movie").unwrap();
        let title = "The.Matrix.1999.2160p.BluRay";
        let one =
            movie_sab_download(&db, movie_id, profiles[0], client, 7, title, &old_source).await;
        let two =
            movie_sab_download(&db, movie_id, profiles[0], client, 7, title, &new_source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());

        let old = import_with(&context, one).await.unwrap();
        let target = old.target.expect("the old movie target");
        assert!(!old_source.exists());
        let upgraded = import_with(&context, two).await.unwrap();

        assert!(!upgraded.already);
        assert_ne!(upgraded.file_id, old.file_id);
        assert_eq!(upgraded.target.as_deref(), Some(target.as_path()));
        assert_eq!(fs::read(&target).unwrap(), b"new movie");
        assert!(!new_source.exists(), "the usenet source is moved");
        assert!(bin_has_bytes(bin.path(), b"old movie"));
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].id, upgraded.file_id.unwrap());
    }

    #[tokio::test]
    async fn a_same_name_movie_upgrade_replaces_sidecars_and_discards_old_ones() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_stem = "The.Matrix.1999.1080p.BluRay";
        let old_source = downloads.path().join(format!("{old_stem}.mkv"));
        fs::write(&old_source, b"old movie").unwrap();
        fs::write(
            downloads.path().join(format!("{old_stem}.en.srt")),
            b"old en",
        )
        .unwrap();
        fs::write(
            downloads.path().join(format!("{old_stem}.fr.srt")),
            b"old fr",
        )
        .unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let target = dir.join("The Matrix (1999) Bluray-1080p.mkv");
        assert_eq!(
            fs::read(dir.join("The Matrix (1999) Bluray-1080p.en.srt")).unwrap(),
            b"old en"
        );

        let new_stem = "The.Matrix.1999.1080p.BluRay.REPACK";
        let new_source = downloads.path().join(format!("{new_stem}.mkv"));
        fs::write(&new_source, b"new movie").unwrap();
        fs::write(
            downloads.path().join(format!("{new_stem}.en.srt")),
            b"new en",
        )
        .unwrap();
        fs::write(
            downloads.path().join(format!("{new_stem}.de.srt")),
            b"new de",
        )
        .unwrap();
        let two = add_download(&db, movie_id, profiles[0], 7, &new_source).await;
        let old_file = db::movies::files_of(&db, movie_id).await.unwrap()[0].id;
        import_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new movie");
        assert_eq!(
            fs::read(dir.join("The Matrix (1999) Bluray-1080p.en.srt")).unwrap(),
            b"new en"
        );
        assert_eq!(
            fs::read(dir.join("The Matrix (1999) Bluray-1080p.de.srt")).unwrap(),
            b"new de"
        );
        assert!(!dir.join("The Matrix (1999) Bluray-1080p.fr.srt").exists());
        for old in [b"old movie".as_slice(), b"old en", b"old fr"] {
            assert!(bin_has_bytes(bin.path(), old));
        }
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_ne!(files[0].id, old_file);
        let rows = db::subtitles::of_movie(&db, movie_id).await.unwrap();
        let mut paths: Vec<&str> = rows.iter().map(|row| row.relative_path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                "The Matrix (1999) Bluray-1080p.de.srt",
                "The Matrix (1999) Bluray-1080p.en.srt"
            ]
        );
        assert!(
            rows.iter()
                .all(|row| row.movie_file_id == Some(files[0].id))
        );
    }

    #[tokio::test]
    async fn injected_failures_at_each_movie_upgrade_step_leave_a_usable_file_and_retry_succeeds() {
        for step in [
            "backup",
            "place",
            "sidecars",
            "sidecar_backup",
            "sidecar",
            "remove_source",
            "discard",
            "db",
        ] {
            let (db, _dir) = temp_db().await;
            let library = tempfile::tempdir().unwrap();
            let old_downloads = tempfile::tempdir().unwrap();
            let new_downloads = tempfile::tempdir().unwrap();
            let bin = tempfile::tempdir().unwrap();
            let first = quality_profile(&db, "First HD").await;
            let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
            let client = sab_client(&db).await;
            let old_stem = "The.Matrix.1999.1080p.BluRay";
            let old_source = old_downloads.path().join(format!("{old_stem}.mkv"));
            fs::write(&old_source, b"old movie").unwrap();
            fs::write(
                old_downloads.path().join(format!("{old_stem}.en.srt")),
                b"old en",
            )
            .unwrap();
            fs::write(
                old_downloads.path().join(format!("{old_stem}.fr.srt")),
                b"old fr",
            )
            .unwrap();
            let title = "The.Matrix.1999.2160p.BluRay";
            let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
            let mut context = context(&db).await;
            context.recycle_bin = Some(bin.path().to_path_buf());
            import_with(&context, one).await.unwrap();
            let dir = library.path().join("The Matrix (1999)");
            let target = dir.join("The Matrix (1999) Bluray-1080p.mkv");

            let new_stem = "The.Matrix.1999.1080p.BluRay.REPACK";
            let new_source = new_downloads.path().join(format!("{new_stem}.mkv"));
            fs::write(&new_source, b"new movie").unwrap();
            fs::write(
                new_downloads.path().join(format!("{new_stem}.en.srt")),
                b"new en",
            )
            .unwrap();
            fs::write(
                new_downloads.path().join(format!("{new_stem}.de.srt")),
                b"new de",
            )
            .unwrap();
            let two =
                movie_sab_download(&db, movie_id, profiles[0], client, 7, title, &new_source).await;
            let old_file = db::movies::files_of(&db, movie_id).await.unwrap()[0].id;

            fail_next_swap_step(step, &target);
            if step == "remove_source" {
                force_cross_device_next(&target);
            }
            let error = import_with(&context, two).await.unwrap_err();
            assert!(error.to_string().contains(step), "{step}: {error}");
            assert!(target.exists(), "{step}: target must stay present");
            let content = fs::read(&target).unwrap();
            assert!(
                content == b"old movie" || content == b"new movie",
                "{step}: target has neither old nor new content"
            );
            if content == b"new movie" {
                assert!(
                    bin_has_bytes(bin.path(), b"old movie"),
                    "{step}: old copy kept"
                );
            } else {
                assert!(new_source.exists(), "{step}: new source kept");
            }

            let outcome = import_with(&context, two).await.unwrap();
            assert!(!outcome.already);
            assert_eq!(fs::read(&target).unwrap(), b"new movie");
            let files = db::movies::files_of(&db, movie_id).await.unwrap();
            assert_eq!(files.len(), 1, "{step}");
            assert_ne!(files[0].id, old_file, "{step}");
            assert!(bin_has_bytes(bin.path(), b"old movie"), "{step}");
            assert!(bin_has_bytes(bin.path(), b"old en"), "{step}");
            assert_eq!(
                fs::read(dir.join("The Matrix (1999) Bluray-1080p.en.srt")).unwrap(),
                b"new en",
                "{step}"
            );
            assert_eq!(
                fs::read(dir.join("The Matrix (1999) Bluray-1080p.de.srt")).unwrap(),
                b"new de",
                "{step}"
            );
            let rows = db::subtitles::of_movie(&db, movie_id).await.unwrap();
            assert_eq!(rows.len(), 2, "{step}");
        }
    }

    #[tokio::test]
    async fn a_long_same_name_movie_upgrade_uses_a_short_marked_temp_path() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let movie_dir = library.path().join("The Matrix (1999)");
        #[cfg(windows)]
        let name_len = {
            use std::os::windows::ffi::OsStrExt;
            let target_prefix = movie_dir.as_os_str().encode_wide().count() + 1;
            let source_prefix = new_downloads.path().as_os_str().encode_wide().count() + 1;
            PATH_LIMIT - target_prefix.max(source_prefix) - 1
        };
        #[cfg(unix)]
        let name_len = 244usize;
        let name = format!("{}.mkv", "a".repeat(name_len - 4));
        let old_source = old_downloads.path().join(&name);
        fs::write(&old_source, b"old long movie").unwrap();
        let new_source = new_downloads.path().join(&name);
        fs::write(&new_source, b"new long movie").unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let two = add_download(&db, movie_id, profiles[0], 7, &new_source).await;
        let mut context = context(&db).await;
        context.naming.rename_movies = false;
        context.use_hardlinks = false;
        import_with(&context, one).await.unwrap();
        let target = movie_dir.join(&name);

        import_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new long movie");
        assert!(
            fs::read_dir(&movie_dir)
                .unwrap()
                .flatten()
                .all(|entry| !is_temp_file_name(&entry.file_name().to_string_lossy()))
        );
    }

    #[tokio::test]
    async fn a_usenet_same_name_episode_upgrade_moves_the_new_file_and_recycles_the_old_one() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let client = sab_client(&db).await;
        let old_title = "Example.Show.S01E01.1080p.WEBDL.x264-OLD";
        let new_title = "Example.Show.S01E01.1080p.WEBDL.x264-NEW";
        let old_source = old_downloads.path().join(format!("{old_title}.mkv"));
        fs::write(&old_source, b"old episode").unwrap();
        let new_source = new_downloads.path().join(format!("{new_title}.mkv"));
        fs::write(&new_source, b"new episode").unwrap();
        let one = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            old_title,
            Some(client),
            &old_source,
        )
        .await;
        let two = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            new_title,
            Some(client),
            &new_source,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_tv_with(&context, one).await.unwrap();
        let target = old.targets[0].clone();
        let old_file = old.files[0].file_id;
        assert!(!old_source.exists());

        let upgraded = import_tv_with(&context, two).await.unwrap();

        assert!(!upgraded.already);
        assert_ne!(upgraded.files[0].file_id, old_file);
        assert_eq!(fs::read(&target).unwrap(), b"new episode");
        assert!(!new_source.exists());
        assert!(bin_has_bytes(bin.path(), b"old episode"));
        let files = db::shows::files_of(&db, show_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].id, upgraded.files[0].file_id);
    }

    #[tokio::test]
    async fn a_same_name_episode_upgrade_replaces_sidecars_and_records_the_new_ones() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let old_title = "Example.Show.S01E01.1080p.WEBDL.x264-OLD";
        let new_title = "Example.Show.S01E01.1080p.WEBDL.x264-NEW";
        let old_source = old_downloads.path().join(format!("{old_title}.mkv"));
        fs::write(&old_source, b"old episode").unwrap();
        fs::write(
            old_downloads.path().join(format!("{old_title}.en.srt")),
            b"old en",
        )
        .unwrap();
        fs::write(
            old_downloads.path().join(format!("{old_title}.fr.srt")),
            b"old fr",
        )
        .unwrap();
        let one = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            old_title,
            None,
            &old_source,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        import_tv_with(&context, one).await.unwrap();
        let show_dir = library.path().join("Example Show");
        let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
        let target = show_dir.join(relative);
        let sidecar_dir = target.parent().unwrap();
        assert_eq!(
            fs::read(sidecar_dir.join("Example Show - S01E01 - Episode 1 WEBDL-1080p.en.srt"))
                .unwrap(),
            b"old en"
        );
        let old_file = db::shows::files_of(&db, show_id).await.unwrap()[0].id;

        let new_source = new_downloads.path().join(format!("{new_title}.mkv"));
        fs::write(&new_source, b"new episode").unwrap();
        fs::write(
            new_downloads.path().join(format!("{new_title}.en.srt")),
            b"new en",
        )
        .unwrap();
        fs::write(
            new_downloads.path().join(format!("{new_title}.de.srt")),
            b"new de",
        )
        .unwrap();
        let two = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            new_title,
            None,
            &new_source,
        )
        .await;
        import_tv_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new episode");
        assert_eq!(
            fs::read(sidecar_dir.join("Example Show - S01E01 - Episode 1 WEBDL-1080p.en.srt"))
                .unwrap(),
            b"new en"
        );
        assert_eq!(
            fs::read(sidecar_dir.join("Example Show - S01E01 - Episode 1 WEBDL-1080p.de.srt"))
                .unwrap(),
            b"new de"
        );
        assert!(
            !sidecar_dir
                .join("Example Show - S01E01 - Episode 1 WEBDL-1080p.fr.srt")
                .exists()
        );
        for old in [b"old episode".as_slice(), b"old en", b"old fr"] {
            assert!(bin_has_bytes(bin.path(), old));
        }
        let files = db::shows::files_of(&db, show_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_ne!(files[0].id, old_file);
        let rows = db::subtitles::of_show(&db, show_id).await.unwrap();
        let mut paths: Vec<&str> = rows.iter().map(|row| row.relative_path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.de.srt",
                "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.en.srt"
            ]
        );
        assert!(
            rows.iter()
                .all(|row| row.episode_file_id == Some(files[0].id))
        );
    }

    #[tokio::test]
    async fn injected_failures_at_each_tv_upgrade_step_leave_a_usable_file_and_retry_succeeds() {
        for step in [
            "backup",
            "place",
            "sidecars",
            "sidecar_backup",
            "sidecar",
            "remove_source",
            "discard",
            "db",
        ] {
            let (db, _dir) = temp_db().await;
            let library = tempfile::tempdir().unwrap();
            let old_downloads = tempfile::tempdir().unwrap();
            let new_downloads = tempfile::tempdir().unwrap();
            let bin = tempfile::tempdir().unwrap();
            let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
            let client = sab_client(&db).await;
            let old_title = "Example.Show.S01E01.1080p.WEBDL.x264-OLD";
            let new_title = "Example.Show.S01E01.1080p.WEBDL.x264-NEW";
            let old_source = old_downloads.path().join(format!("{old_title}.mkv"));
            fs::write(&old_source, b"old episode").unwrap();
            fs::write(
                old_downloads.path().join(format!("{old_title}.en.srt")),
                b"old en",
            )
            .unwrap();
            fs::write(
                old_downloads.path().join(format!("{old_title}.fr.srt")),
                b"old fr",
            )
            .unwrap();
            let one = show_download(
                &db,
                show_id,
                profile_id,
                vec![episode_ids[0]],
                old_title,
                None,
                &old_source,
            )
            .await;
            let mut context = context(&db).await;
            context.recycle_bin = Some(bin.path().to_path_buf());
            import_tv_with(&context, one).await.unwrap();
            let show_dir = library.path().join("Example Show");
            let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
            let target = show_dir.join(relative);
            let sidecar_dir = target.parent().unwrap();
            let old_file = db::shows::files_of(&db, show_id).await.unwrap()[0].id;

            let new_source = new_downloads.path().join(format!("{new_title}.mkv"));
            fs::write(&new_source, b"new episode").unwrap();
            fs::write(
                new_downloads.path().join(format!("{new_title}.en.srt")),
                b"new en",
            )
            .unwrap();
            fs::write(
                new_downloads.path().join(format!("{new_title}.de.srt")),
                b"new de",
            )
            .unwrap();
            let two = show_download(
                &db,
                show_id,
                profile_id,
                vec![episode_ids[0]],
                new_title,
                Some(client),
                &new_source,
            )
            .await;

            fail_next_swap_step(step, &target);
            if step == "remove_source" {
                force_cross_device_next(&target);
            }
            let error = import_tv_with(&context, two).await.unwrap_err();
            assert!(error.to_string().contains(step), "{step}: {error}");
            assert!(target.exists(), "{step}: target must stay present");
            let content = fs::read(&target).unwrap();
            assert!(
                content == b"old episode" || content == b"new episode",
                "{step}: target has neither old nor new content"
            );
            if content == b"new episode" {
                assert!(
                    bin_has_bytes(bin.path(), b"old episode"),
                    "{step}: old copy kept"
                );
            } else {
                assert!(new_source.exists(), "{step}: new source kept");
            }

            let outcome = import_tv_with(&context, two).await.unwrap();
            assert!(!outcome.already, "{step}");
            assert_eq!(fs::read(&target).unwrap(), b"new episode");
            let files = db::shows::files_of(&db, show_id).await.unwrap();
            assert_eq!(files.len(), 1, "{step}");
            assert_ne!(files[0].id, old_file, "{step}");
            assert!(bin_has_bytes(bin.path(), b"old episode"), "{step}");
            assert!(bin_has_bytes(bin.path(), b"old en"), "{step}");
            assert!(bin_has_bytes(bin.path(), b"old fr"), "{step}");
            assert_eq!(
                fs::read(sidecar_dir.join("Example Show - S01E01 - Episode 1 WEBDL-1080p.en.srt"))
                    .unwrap(),
                b"new en",
                "{step}"
            );
            assert_eq!(
                fs::read(sidecar_dir.join("Example Show - S01E01 - Episode 1 WEBDL-1080p.de.srt"))
                    .unwrap(),
                b"new de",
                "{step}"
            );
            let rows = db::subtitles::of_show(&db, show_id).await.unwrap();
            assert_eq!(rows.len(), 2, "{step}");
            assert!(
                rows.iter()
                    .all(|row| row.episode_file_id == Some(files[0].id)),
                "{step}"
            );
        }
    }

    #[tokio::test]
    async fn a_single_episode_download_takes_the_proper_version_from_the_release_title() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let title = "Example.Show.S01E01.PROPER.1080p.WEBDL.x264-GRP";
        let source = downloads
            .path()
            .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv");
        fs::write(&source, b"proper episode").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &source,
        )
        .await;
        import_tv_with(&context(&db).await, download).await.unwrap();

        let target = library
            .path()
            .join("Example Show")
            .join("Season 1")
            .join("Example Show - S01E01 - Episode 1 WEBDL-1080p Proper.mkv");
        assert_eq!(fs::read(&target).unwrap(), b"proper episode");
    }

    #[tokio::test]
    async fn a_same_name_movie_upgrade_keeps_the_recorded_path_case_in_the_plan() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let client = sab_client(&db).await;
        let old_name = "The.Matrix.1999.1080p.BluRay.mkv";
        let new_name = "the.matrix.1999.1080p.bluray.mkv";
        let old_source = old_downloads.path().join(old_name);
        fs::write(&old_source, b"old movie").unwrap();
        let new_source = new_downloads.path().join(new_name);
        fs::write(&new_source, b"new movie").unwrap();
        let title = "The.Matrix.1999.2160p.BluRay";
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let two =
            movie_sab_download(&db, movie_id, profiles[0], client, 7, title, &new_source).await;
        let mut context = context(&db).await;
        context.naming.rename_movies = false;
        context.recycle_bin = Some(bin.path().to_path_buf());
        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let target = dir.join(old_name);

        fail_next_swap_step("db", &target);
        let error = import_with(&context, two).await.unwrap_err();
        assert!(error.to_string().contains("db"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"new movie");
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        let old_id = files[0].id;

        import_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new movie");
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, old_name);
        assert_ne!(files[0].id, old_id);
    }

    #[tokio::test]
    async fn a_v2_release_title_sets_the_version_of_a_single_episode_file_without_it() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let title = "Example.Show.S01E01.v2.1080p.WEBDL.x264-GRP";
        let source = downloads
            .path()
            .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv");
        fs::write(&source, b"v2 episode").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &source,
        )
        .await;
        import_tv_with(&context(&db).await, download).await.unwrap();

        let target = library
            .path()
            .join("Example Show")
            .join("Season 1")
            .join("Example Show - S01E01 - Episode 1 WEBDL-1080p Proper.mkv");
        assert_eq!(fs::read(&target).unwrap(), b"v2 episode");
    }

    #[tokio::test]
    async fn a_season_pack_does_not_take_the_version_from_its_release_title() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let title = "Example.Show.S01.PROPER.1080p.WEBDL.x264-GRP";
        let source = downloads
            .path()
            .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv");
        fs::write(&source, b"episode 1").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0], episode_ids[1]],
            title,
            None,
            &source,
        )
        .await;
        import_tv_with(&context(&db).await, download).await.unwrap();

        let target = library
            .path()
            .join("Example Show")
            .join("Season 1")
            .join("Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv");
        assert_eq!(fs::read(&target).unwrap(), b"episode 1");
        assert!(
            !library
                .path()
                .join("Example Show")
                .join("Season 1")
                .join("Example Show - S01E01 - Episode 1 WEBDL-1080p Proper.mkv")
                .exists()
        );
    }

    #[tokio::test]
    async fn a_pending_movie_upgrade_with_the_target_as_its_source_keeps_the_only_copy() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let title = "The.Matrix.1999.2160p.BluRay";
        let one = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_with(&context, one).await.unwrap();
        let target = old.target.clone().expect("the old movie target");
        let old_file = db::movies::files_of(&db, movie_id).await.unwrap()[0].clone();

        let client = sab_client(&db).await;
        let two = movie_sab_download(&db, movie_id, profiles[0], client, 7, title, &target).await;
        let plan = serde_json::json!({ "files": [{
            "source": target.to_string_lossy(),
            "relative_path": old_file.relative_path,
            "old_file_id": old_file.id,
        }] });
        db::downloads::set_import_plan(&db, two, Some(plan))
            .await
            .unwrap();

        import_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert!(
            fs::read_dir(bin.path()).unwrap().next().is_none(),
            "the same file must not be copied into the recycle bin"
        );
    }

    #[tokio::test]
    async fn a_pending_tv_upgrade_with_the_target_as_its_source_keeps_the_only_copy() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let client = sab_client(&db).await;
        let old_title = "Example.Show.S01E01.1080p.WEBDL.x264-OLD";
        let old_source = old_downloads.path().join(format!("{old_title}.mkv"));
        fs::write(&old_source, b"episode").unwrap();
        let one = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            old_title,
            Some(client),
            &old_source,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_tv_with(&context, one).await.unwrap();
        let target = old.targets[0].clone();
        let old_file = db::shows::files_of(&db, show_id).await.unwrap()[0].clone();

        let new_title = "Example.Show.S01E01.1080p.WEBDL.x264-NEW";
        let two = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            new_title,
            Some(client),
            &target,
        )
        .await;
        let plan = serde_json::json!({ "files": [{
            "source": target.to_string_lossy(),
            "relative_path": old_file.relative_path,
            "episode_ids": [episode_ids[0]],
            "old_file_id": old_file.id,
        }] });
        db::downloads::set_import_plan(&db, two, Some(plan))
            .await
            .unwrap();

        import_tv_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"episode");
        assert!(
            fs::read_dir(bin.path()).unwrap().next().is_none(),
            "the same file must not be copied into the recycle bin"
        );
    }

    #[tokio::test]
    async fn a_path_check_failure_does_not_add_a_copy_to_the_bin() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let client = sab_client(&db).await;
        let old_source = old_downloads
            .path()
            .join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&old_source, b"old movie").unwrap();
        let new_source = new_downloads
            .path()
            .join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&new_source, b"new movie").unwrap();
        let title = "The.Matrix.1999.2160p.BluRay";
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_with(&context, one).await.unwrap();
        let target = old.target.clone().expect("the old movie target");
        let two =
            movie_sab_download(&db, movie_id, profiles[0], client, 7, title, &new_source).await;

        fail_next_swap_step("place", &target);
        import_with(&context, two).await.unwrap_err();

        assert!(
            fs::read_dir(bin.path()).unwrap().next().is_none(),
            "a failed check before the swap must not add a bin copy"
        );
    }

    #[tokio::test]
    async fn a_failed_bin_backup_leaves_no_empty_timestamp_folder() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let missing = dir.path().join("missing.mkv");
        let error = backup_to_bin(&bin, &missing, "Movies/missing.mkv").unwrap_err();
        assert!(matches!(error, ImportError::Io(_)), "{error:?}");
        let entries: Vec<_> = fs::read_dir(&bin).unwrap().flatten().collect();
        assert!(
            entries.is_empty(),
            "empty timestamp folder left: {entries:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_same_name_movie_upgrade_discards_an_old_sidecar_with_a_different_case() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_stem = "The.Matrix.1999.1080p.BluRay";
        let old_source = old_downloads.path().join(format!("{old_stem}.mkv"));
        fs::write(&old_source, b"old movie").unwrap();
        fs::write(
            old_downloads.path().join(format!("{old_stem}.EN.srt")),
            b"old en",
        )
        .unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let old_sidecar = dir.join("The Matrix (1999) Bluray-1080p.EN.srt");
        assert_eq!(fs::read(&old_sidecar).unwrap(), b"old en");

        let new_stem = "The.Matrix.1999.1080p.BluRay.REPACK";
        let new_source = new_downloads.path().join(format!("{new_stem}.mkv"));
        fs::write(&new_source, b"new movie").unwrap();
        fs::write(
            new_downloads.path().join(format!("{new_stem}.en.srt")),
            b"new en",
        )
        .unwrap();
        let two = add_download(&db, movie_id, profiles[0], 7, &new_source).await;
        import_with(&context, two).await.unwrap();

        assert!(
            !old_sidecar.exists(),
            "old uppercase sidecar must be discarded"
        );
        assert!(bin_has_bytes(bin.path(), b"old en"));
        assert_eq!(
            fs::read(dir.join("The Matrix (1999) Bluray-1080p.en.srt")).unwrap(),
            b"new en"
        );
    }

    #[test]
    fn a_source_metadata_error_is_not_treated_as_moved() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.mkv");
        fs::write(&target, b"old").unwrap();
        #[cfg(unix)]
        let source = {
            use std::os::unix::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_vec(b"bad\0name.mkv".to_vec()))
        };
        #[cfg(windows)]
        let source = {
            use std::os::windows::ffi::OsStringExt;
            let wide: Vec<u16> = "bad\0name.mkv".encode_utf16().collect();
            PathBuf::from(std::ffi::OsString::from_wide(&wide))
        };
        let error = inspect_source(&source, &target).unwrap_err();
        assert!(matches!(error, ImportError::Io(_)), "{error:?}");
    }

    #[tokio::test]
    async fn a_failed_movie_discard_keeps_the_replaced_file_and_reports_it() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_source = old_downloads
            .path()
            .join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&old_source, b"old movie").unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let old_target = dir.join("The Matrix (1999) Bluray-1080p.mkv");
        assert!(old_target.exists());
        let old_id = db::movies::files_of(&db, movie_id).await.unwrap()[0].id;

        let new_source = new_downloads
            .path()
            .join("The.Matrix.1999.2160p.BluRay.mkv");
        fs::write(&new_source, b"new movie").unwrap();
        let two = add_download(&db, movie_id, profiles[0], 19, &new_source).await;
        context.recycle_bin = Some(bin_file);
        let outcome = import_with(&context, two).await.unwrap();

        assert!(outcome.file_id.is_some());
        assert!(outcome.deleted_files.is_empty());
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains("The Matrix (1999) Bluray-1080p.mkv"),
            "{:?}",
            outcome.skipped
        );
        assert!(old_target.exists());
        assert_eq!(
            fs::read(dir.join("The Matrix (1999) Bluray-2160p.mkv")).unwrap(),
            b"new movie"
        );
        let files = db::movies::files_of(&db, movie_id).await.unwrap();
        assert_eq!(files.len(), 2);
        let old = files.iter().find(|file| file.id == old_id).unwrap();
        assert_eq!(
            old.movie_profile_id, None,
            "the kept file becomes unmanaged"
        );
        let new = files
            .iter()
            .find(|file| file.id == outcome.file_id.unwrap())
            .unwrap();
        assert_eq!(new.movie_profile_id, Some(profiles[0]));
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let imported: Vec<serde_json::Value> = rows
            .iter()
            .filter(|row| row.event == "imported")
            .filter_map(|row| serde_json::from_str(&row.data).ok())
            .collect();
        assert!(
            imported.iter().any(|data| {
                data["skipped"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item.as_str()
                            .unwrap_or_default()
                            .contains("Bluray-1080p.mkv")
                    })
                })
            }),
            "{imported:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_movie_discard_emits_an_import_event_without_deleted_files() {
        let (db, _dir) = temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        db::settings::set_bool(&state.db, "naming.rename_movies", true)
            .await
            .unwrap();
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        db::settings::set_string(&state.db, "recycle_bin.path", &bin_file.to_string_lossy())
            .await
            .unwrap();
        let first = quality_profile(&state.db, "First HD").await;
        let (movie_id, profiles) = seed(&state.db, library.path(), &[first]).await;
        let old_source = old_downloads
            .path()
            .join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&old_source, b"old movie").unwrap();
        add_download(&state.db, movie_id, profiles[0], 7, &old_source).await;
        assert_eq!(
            run_pending(&state).await,
            Summary {
                imported: 1,
                failed: 0
            }
        );
        let new_source = new_downloads
            .path()
            .join("The.Matrix.1999.2160p.BluRay.mkv");
        fs::write(&new_source, b"new movie").unwrap();
        let two = add_download(&state.db, movie_id, profiles[0], 19, &new_source).await;
        assert_eq!(
            run_pending(&state).await,
            Summary {
                imported: 1,
                failed: 0
            }
        );
        let stored = db::downloads::find(&state.db, two).await.unwrap().unwrap();
        assert_eq!(stored.state, "imported");
        let events = db::events::list(&state.db).await.unwrap();
        let completed: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "import.completed")
            .collect();
        assert_eq!(completed.len(), 2);
        let failed_discard = completed
            .iter()
            .find(|event| {
                event
                    .payload
                    .get("skipped")
                    .is_some_and(serde_json::Value::is_array)
            })
            .unwrap_or_else(|| panic!("the upgrade event carries the warning: {completed:?}"));
        assert!(
            failed_discard.payload["deletedFiles"]
                .as_array()
                .is_some_and(Vec::is_empty)
        );
        assert_eq!(failed_discard.payload["isUpgrade"], true);
        assert!(
            failed_discard.payload["skipped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry
                    .as_str()
                    .unwrap_or_default()
                    .contains("Bluray-1080p.mkv")),
            "{}",
            failed_discard.payload
        );
    }

    #[tokio::test]
    async fn a_failed_episode_discard_keeps_the_replaced_file_as_unmanaged_and_reports_it() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let show_dir = library.path().join("Example Show");
        let season_dir = show_dir.join("Season 1");
        fs::create_dir_all(&season_dir).unwrap();
        let old_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.mkv";
        fs::write(show_dir.join(old_relative), b"old episode").unwrap();
        let old = db::shows::create_episode_file(
            &db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: old_relative.into(),
                size: 11,
                quality_id: 3,
                release_group: None,
                scene_name: None,
                episode_ids: vec![episode_ids[0]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
        let source = downloads.path().join(format!("{title}.mkv"));
        fs::write(&source, b"new episode").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &source,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin_file);
        let outcome = import_tv_with(&context, download).await.unwrap();

        assert!(outcome.files[0].deleted_files.is_empty());
        assert!(outcome.files[0].is_upgrade);
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains("WEBDL-720p.mkv"),
            "{:?}",
            outcome.skipped
        );
        let new_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
        assert!(show_dir.join(old_relative).exists());
        assert!(show_dir.join(new_relative).exists());
        let files = db::shows::files_of(&db, show_id).await.unwrap();
        assert_eq!(files.len(), 2);
        let kept = files.iter().find(|file| file.id == old.id).unwrap();
        assert_eq!(
            kept.show_profile_id, None,
            "the kept file becomes unmanaged"
        );
        let links = db::shows::episodes_of_file(&db, old.id).await.unwrap();
        assert_eq!(
            links.iter().map(|episode| episode.id).collect::<Vec<_>>(),
            [episode_ids[0]]
        );
        let new = files
            .iter()
            .find(|file| file.relative_path == new_relative)
            .expect("the new managed file");
        assert_eq!(new.show_profile_id, Some(profile_id));
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying: Vec<serde_json::Value> = rows
            .iter()
            .filter(|row| row.event == "imported")
            .filter(|row| row.data.contains("WEBDL-720p.mkv"))
            .filter_map(|row| serde_json::from_str(&row.data).ok())
            .collect();
        assert_eq!(
            carrying.len(),
            1,
            "the warning must appear in one history row: {carrying:?}"
        );
        assert_eq!(
            carrying[0]["fileId"],
            serde_json::json!(outcome.files[0].file_id),
            "the per-file row carries the warning: {carrying:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pending_movie_upgrade_with_a_symlink_to_the_target_keeps_the_only_copy() {
        use std::os::unix::fs::symlink;

        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let title = "The.Matrix.1999.2160p.BluRay";
        let one = add_download(&db, movie_id, profiles[0], 7, &source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_with(&context, one).await.unwrap();
        let target = old.target.clone().expect("the old movie target");
        let old_file = db::movies::files_of(&db, movie_id).await.unwrap()[0].clone();

        let link = downloads.path().join("linked.mkv");
        symlink(&target, &link).unwrap();
        let client = sab_client(&db).await;
        let two = movie_sab_download(&db, movie_id, profiles[0], client, 7, title, &link).await;
        let plan = serde_json::json!({ "files": [{
            "source": link.to_string_lossy(),
            "relative_path": old_file.relative_path,
            "old_file_id": old_file.id,
        }] });
        db::downloads::set_import_plan(&db, two, Some(plan))
            .await
            .unwrap();

        import_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"movie");
        assert!(link.symlink_metadata().is_ok(), "the symlink source stays");
        assert!(fs::read_dir(bin.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn a_failed_subtitle_discard_on_a_same_name_movie_upgrade_is_a_warning() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let stem = "The.Matrix.1999.1080p.BluRay";
        let old_source = old_downloads.path().join(format!("{stem}.mkv"));
        fs::write(&old_source, b"old movie").unwrap();
        fs::write(
            old_downloads.path().join(format!("{stem}.en.srt")),
            b"old en",
        )
        .unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_with(&context, one).await.unwrap();
        let target = old.target.expect("the old target");
        let old_file = old.file_id.expect("the old file id");

        let new_source = new_downloads.path().join(format!("{stem}.mkv"));
        fs::write(&new_source, b"new movie").unwrap();
        let two = add_download(&db, movie_id, profiles[0], 7, &new_source).await;
        crate::subtitles::fail_next_subtitle_discard();
        let outcome = import_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new movie");
        assert!(outcome.is_upgrade);
        assert_eq!(outcome.deleted_files.len(), 1);
        assert_eq!(outcome.deleted_files[0].id, old_file);
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains("subtitles"),
            "{:?}",
            outcome.skipped
        );
        let old_sub = target.with_file_name(format!(
            "{}.en.srt",
            target.file_stem().unwrap().to_string_lossy()
        ));
        assert!(
            old_sub.exists(),
            "the failed subtitle discard leaves the file"
        );
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| {
                row.data
                    .contains("could not remove the replaced file's subtitles")
            })
            .count();
        assert_eq!(carrying, 1, "the warning appears in one history row");
    }

    #[tokio::test]
    async fn a_failed_subtitle_discard_on_a_tv_upgrade_is_a_warning() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let old_title = "Example.Show.S01E01.1080p.WEBDL.x264-OLD";
        let old_source = old_downloads.path().join(format!("{old_title}.mkv"));
        fs::write(&old_source, b"old episode").unwrap();
        fs::write(
            old_downloads.path().join(format!("{old_title}.en.srt")),
            b"old en",
        )
        .unwrap();
        let one = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            old_title,
            None,
            &old_source,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_tv_with(&context, one).await.unwrap();
        let target = old.targets[0].clone();
        let old_file = old.files[0].file_id;

        let new_title = "Example.Show.S01E01.1080p.WEBDL.x264-NEW";
        let new_source = new_downloads.path().join(format!("{new_title}.mkv"));
        fs::write(&new_source, b"new episode").unwrap();
        let two = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            new_title,
            None,
            &new_source,
        )
        .await;
        crate::subtitles::fail_next_subtitle_discard();
        let outcome = import_tv_with(&context, two).await.unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new episode");
        assert!(outcome.files[0].is_upgrade);
        assert_eq!(outcome.files[0].deleted_files.len(), 1);
        assert_eq!(outcome.files[0].deleted_files[0].id, old_file);
        assert_eq!(
            outcome.files[0].warnings.len(),
            1,
            "{:?}",
            outcome.files[0].warnings
        );
        assert!(
            outcome.files[0].warnings[0].contains("subtitles"),
            "{:?}",
            outcome.files[0].warnings
        );
        let old_sub = target.with_file_name(format!(
            "{}.en.srt",
            target.file_stem().unwrap().to_string_lossy()
        ));
        assert!(
            old_sub.exists(),
            "the failed subtitle discard leaves the file"
        );
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| {
                row.data
                    .contains("could not remove the replaced file's subtitles")
            })
            .count();
        assert_eq!(carrying, 1, "the warning appears in one history row");
    }

    #[tokio::test]
    async fn a_failed_subtitle_discard_after_removing_a_movie_is_a_warning() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let old_downloads = tempfile::tempdir().unwrap();
        let new_downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let first = quality_profile(&db, "First HD").await;
        let (movie_id, profiles) = seed(&db, library.path(), &[first]).await;
        let old_stem = "The.Matrix.1999.1080p.BluRay";
        let old_source = old_downloads.path().join(format!("{old_stem}.mkv"));
        fs::write(&old_source, b"old movie").unwrap();
        fs::write(
            old_downloads.path().join(format!("{old_stem}.en.srt")),
            b"old en",
        )
        .unwrap();
        let one = add_download(&db, movie_id, profiles[0], 7, &old_source).await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        let old = import_with(&context, one).await.unwrap();
        let dir = library.path().join("The Matrix (1999)");
        let old_target = dir.join("The Matrix (1999) Bluray-1080p.mkv");
        let old_file = old.file_id.expect("the old file id");

        let new_source = new_downloads
            .path()
            .join("The.Matrix.1999.2160p.BluRay.mkv");
        fs::write(&new_source, b"new movie").unwrap();
        let two = add_download(&db, movie_id, profiles[0], 19, &new_source).await;
        crate::subtitles::fail_next_subtitle_discard();
        let outcome = import_with(&context, two).await.unwrap();

        assert!(!old_target.exists(), "the old video was removed");
        assert!(dir.join("The Matrix (1999) Bluray-2160p.mkv").exists());
        assert!(outcome.is_upgrade);
        assert_eq!(outcome.deleted_files.len(), 1);
        assert_eq!(outcome.deleted_files[0].id, old_file);
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains("subtitles"),
            "{:?}",
            outcome.skipped
        );
        assert!(
            dir.join("The Matrix (1999) Bluray-1080p.en.srt").exists(),
            "the failed subtitle discard leaves the file"
        );
    }

    #[tokio::test]
    async fn a_failed_subtitle_discard_after_removing_an_episode_is_a_warning() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let show_dir = library.path().join("Example Show");
        let season_dir = show_dir.join("Season 1");
        fs::create_dir_all(&season_dir).unwrap();
        let old_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.mkv";
        let old_sub = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.en.srt";
        fs::write(show_dir.join(old_relative), b"old episode").unwrap();
        fs::write(show_dir.join(old_sub), b"old en").unwrap();
        let old = db::shows::create_episode_file(
            &db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: old_relative.into(),
                size: 11,
                quality_id: 3,
                release_group: None,
                scene_name: None,
                episode_ids: vec![episode_ids[0]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        db::subtitles::record_external(
            &db,
            db::subtitles::Target::EpisodeFile(old.id),
            &[db::subtitles::Found {
                language: "en".into(),
                kind: unseenarr_core::subtitle::Kind::Normal,
                relative_path: old_sub.into(),
            }],
        )
        .await
        .unwrap();
        let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
        let source = downloads.path().join(format!("{title}.mkv"));
        fs::write(&source, b"new episode").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &source,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin.path().to_path_buf());
        crate::subtitles::fail_next_subtitle_discard();
        let outcome = import_tv_with(&context, download).await.unwrap();

        assert!(!show_dir.join(old_relative).exists());
        assert!(show_dir.join(old_sub).exists());
        assert!(
            show_dir
                .join("Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv")
                .exists()
        );
        assert!(outcome.files[0].is_upgrade);
        assert_eq!(outcome.files[0].deleted_files.len(), 1);
        assert_eq!(outcome.files[0].deleted_files[0].id, old.id);
        assert_eq!(
            outcome.files[0].warnings.len(),
            1,
            "{:?}",
            outcome.files[0].warnings
        );
        assert!(
            outcome.files[0].warnings[0].contains("subtitles"),
            "{:?}",
            outcome.files[0].warnings
        );
    }

    #[tokio::test]
    async fn a_tv_pack_event_carries_only_its_own_warning_and_one_history_row() {
        let (db, _dir) = temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        db::settings::set_bool(&state.db, "naming.rename_episodes", true)
            .await
            .unwrap();
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        db::settings::set_string(&state.db, "recycle_bin.path", &bin_file.to_string_lossy())
            .await
            .unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&state.db, library.path()).await;
        let show_dir = library.path().join("Example Show");
        let season_dir = show_dir.join("Season 1");
        fs::create_dir_all(&season_dir).unwrap();
        let old_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.mkv";
        fs::write(show_dir.join(old_relative), b"old episode").unwrap();
        db::shows::create_episode_file(
            &state.db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: old_relative.into(),
                size: 11,
                quality_id: 3,
                release_group: None,
                scene_name: None,
                episode_ids: vec![episode_ids[0]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        let pack = downloads.path().join("pack");
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            pack.join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv"),
            b"new episode 1",
        )
        .unwrap();
        fs::write(
            pack.join("Example.Show.S01E02.1080p.WEBDL.x264-GRP.mkv"),
            b"new episode 2",
        )
        .unwrap();
        fs::write(
            pack.join("Example.Show.S02E09.1080p.WEBDL.x264-GRP.mkv"),
            b"other episode",
        )
        .unwrap();
        let download = db::downloads::create_for_show(
            &state.db,
            db::downloads::NewShowDownload {
                show_profile_id: Some(profile_id),
                show_id,
                episode_ids: vec![episode_ids[0], episode_ids[1]],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "pack-own-warning".into(),
                release_title: "Example.Show.S01.1080p.WEBDL.x264-GRP".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 30,
                state: "completed".into(),
            },
        )
        .await
        .unwrap();
        db::downloads::set_content_path(&state.db, download.id, &pack.to_string_lossy())
            .await
            .unwrap();

        assert_eq!(
            run_pending(&state).await,
            Summary {
                imported: 1,
                failed: 0
            }
        );
        let events = db::events::list(&state.db).await.unwrap();
        let completed: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "import.completed")
            .collect();
        assert_eq!(completed.len(), 2);
        let with_warning: Vec<_> = completed
            .iter()
            .filter(|event| {
                event
                    .payload
                    .get("skipped")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|entries| !entries.is_empty())
            })
            .copied()
            .collect();
        assert_eq!(with_warning.len(), 1, "{completed:?}");
        let message = with_warning[0].payload["message"]
            .as_str()
            .expect("the warning message");
        assert!(message.contains("WEBDL-720p.mkv"), "{message}");
        assert!(!message.contains("S02E09"), "{message}");
        assert_eq!(with_warning[0].payload["isUpgrade"], true);
        let quiet = completed
            .iter()
            .find(|event| event.dedupe_key != with_warning[0].dedupe_key)
            .expect("the other imported file");
        assert!(quiet.payload.get("message").is_none(), "{}", quiet.payload);
        assert!(
            quiet.payload["skipped"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "{}",
            quiet.payload
        );
        let rows = db::entities::history::Entity::find()
            .all(&state.db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| row.event == "imported" && row.data.contains("WEBDL-720p.mkv"))
            .count();
        assert_eq!(carrying, 1, "the warning appears in one history row");
        let skipped_row = rows
            .iter()
            .find(|row| row.event == "imported" && row.data.contains("S02E09"))
            .expect("the skipped file is in history");
        assert!(
            !skipped_row.data.contains("WEBDL-720p.mkv"),
            "{}",
            skipped_row.data
        );
    }

    #[tokio::test]
    async fn a_kept_multi_episode_file_keeps_its_original_episode_links() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let show_dir = library.path().join("Example Show");
        let season_dir = show_dir.join("Season 1");
        fs::create_dir_all(&season_dir).unwrap();
        let old_relative = "Season 1/Old.Multi.WEBDL-720p.mkv";
        fs::write(show_dir.join(old_relative), b"old episodes").unwrap();
        let old = db::shows::create_episode_file(
            &db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: old_relative.into(),
                size: 12,
                quality_id: 3,
                release_group: None,
                scene_name: None,
                episode_ids: vec![episode_ids[0], episode_ids[1]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        let pack = downloads.path().join("pack");
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            pack.join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv"),
            b"new episode 1",
        )
        .unwrap();
        fs::write(
            pack.join("Example.Show.S01E02.1080p.WEBDL.x264-GRP.mkv"),
            b"new episode 2",
        )
        .unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0], episode_ids[1]],
            "Example.Show.S01.1080p.WEBDL.x264-GRP",
            None,
            &pack,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin_file);
        import_tv_with(&context, download).await.unwrap();

        let files = db::shows::files_of(&db, show_id).await.unwrap();
        let kept = files.iter().find(|file| file.id == old.id).unwrap();
        assert_eq!(kept.show_profile_id, None);
        let links = db::shows::episodes_of_file(&db, old.id).await.unwrap();
        assert_eq!(
            links.iter().map(|episode| episode.id).collect::<Vec<_>>(),
            [episode_ids[0], episode_ids[1]]
        );
        assert!(show_dir.join(old_relative).exists());
    }

    #[tokio::test]
    async fn an_episode_file_outside_the_show_folder_stays_unmanaged_and_warns() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        fs::write(library.path().join("outside.mkv"), b"outside").unwrap();
        let old = db::shows::create_episode_file(
            &db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: "../outside.mkv".into(),
                size: 7,
                quality_id: 3,
                release_group: None,
                scene_name: None,
                episode_ids: vec![episode_ids[0]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
        let source = downloads.path().join(format!("{title}.mkv"));
        fs::write(&source, b"new episode").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &source,
        )
        .await;
        let outcome = import_tv_with(&context(&db).await, download).await.unwrap();

        assert!(outcome.files[0].deleted_files.is_empty());
        assert!(outcome.files[0].is_upgrade);
        assert_eq!(outcome.files[0].warnings.len(), 1);
        assert!(
            outcome.files[0].warnings[0].contains("outside the show folder"),
            "{:?}",
            outcome.files[0].warnings
        );
        let files = db::shows::files_of(&db, show_id).await.unwrap();
        let kept = files.iter().find(|file| file.id == old.id).unwrap();
        assert_eq!(kept.show_profile_id, None);
        let links = db::shows::episodes_of_file(&db, old.id).await.unwrap();
        assert_eq!(
            links.iter().map(|episode| episode.id).collect::<Vec<_>>(),
            [episode_ids[0]]
        );
        assert!(library.path().join("outside.mkv").exists());
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| row.data.contains("outside the show folder"))
            .count();
        assert_eq!(carrying, 1, "the warning appears in one history row");
    }

    #[tokio::test]
    async fn a_claimed_unmanaged_file_records_its_discard_warning_in_history() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let bin_parent = tempfile::tempdir().unwrap();
        let bin_file = bin_parent.path().join("bin");
        fs::write(&bin_file, b"not a folder").unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let show_dir = library.path().join("Example Show");
        let season_dir = show_dir.join("Season 1");
        fs::create_dir_all(&season_dir).unwrap();
        let target_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
        fs::write(show_dir.join(target_relative), b"new episode").unwrap();
        db::shows::create_episode_file(
            &db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: None,
                relative_path: target_relative.into(),
                size: 11,
                quality_id: 3,
                release_group: None,
                scene_name: None,
                episode_ids: vec![episode_ids[0]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        let old_relative = "Season 1/Old.Managed.WEBDL-720p.mkv";
        fs::write(show_dir.join(old_relative), b"old episode").unwrap();
        db::shows::create_episode_file(
            &db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: old_relative.into(),
                size: 11,
                quality_id: 3,
                release_group: None,
                scene_name: None,
                episode_ids: vec![episode_ids[0]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
        let source = downloads.path().join(format!("{title}.mkv"));
        fs::write(&source, b"new episode").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &source,
        )
        .await;
        let mut context = context(&db).await;
        context.recycle_bin = Some(bin_file);
        let outcome = import_tv_with(&context, download).await.unwrap();

        assert!(outcome.files[0].deleted_files.is_empty());
        assert!(outcome.files[0].is_upgrade);
        assert_eq!(outcome.files[0].warnings.len(), 1);
        assert!(
            outcome.files[0].warnings[0].contains("Old.Managed.WEBDL-720p.mkv"),
            "{:?}",
            outcome.files[0].warnings
        );
        let rows = db::entities::history::Entity::find()
            .all(&db)
            .await
            .unwrap();
        let carrying = rows
            .iter()
            .filter(|row| row.data.contains("Old.Managed.WEBDL-720p.mkv"))
            .count();
        assert_eq!(
            carrying, 1,
            "a branch without a per-file row must still record the warning once"
        );
    }
    #[tokio::test]
    async fn already_imported_tv_ignores_a_file_outside_the_show_folder() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
        fs::write(library.path().join("outside.mkv"), b"outside").unwrap();
        db::shows::create_episode_file(
            &db,
            &db::shows::NewEpisodeFile {
                show_id,
                show_profile_id: Some(profile_id),
                relative_path: "../outside.mkv".into(),
                size: 7,
                quality_id: 3,
                release_group: None,
                scene_name: Some(title.into()),
                episode_ids: vec![episode_ids[0]],
                indexer_flags: None,
            },
        )
        .await
        .unwrap();
        let folder = downloads.path().join("pack");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("Unrelated.S02E09.mkv"), b"other").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &folder,
        )
        .await;
        let context = context(&db).await;

        let error = import_tv_with(&context, download).await.unwrap_err();

        assert!(error.to_string().contains("no match"), "{error}");
        let files = db::shows::files_of(&db, show_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].show_profile_id, Some(profile_id));
    }

    #[tokio::test]
    async fn a_recovered_plan_file_outside_the_show_folder_is_refused() {
        let (db, _dir) = temp_db().await;
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let (show_id, episode_ids, profile_id) = seed_show(&db, library.path()).await;
        let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
        fs::write(library.path().join("outside.mkv"), b"outside").unwrap();
        let folder = downloads.path().join("pack");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("Unrelated.S02E09.mkv"), b"other").unwrap();
        let download = show_download(
            &db,
            show_id,
            profile_id,
            vec![episode_ids[0]],
            title,
            None,
            &folder,
        )
        .await;
        let missing_source = downloads.path().join("gone").join(format!("{title}.mkv"));
        let plan = serde_json::json!({"files": [{
            "source": missing_source.to_string_lossy(),
            "relative_path": "../outside.mkv",
            "episode_ids": [episode_ids[0]],
            "release_group": null,
            "scene_name": title,
        }]});
        db::downloads::set_import_plan(&db, download, Some(plan))
            .await
            .unwrap();
        let context = context(&db).await;

        let error = import_tv_with(&context, download).await.unwrap_err();

        assert!(matches!(error, ImportError::Invalid(_)), "{error:?}");
        assert!(error.to_string().contains("unsafe file path"), "{error}");
        assert!(db::shows::files_of(&db, show_id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn run_pending_changes_nothing_when_settings_cannot_be_read() {
        let (db, _dir) = temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let library = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let profile = quality_profile(&state.db, "Read Error HD").await;
        let (movie_id, profiles) = seed(&state.db, library.path(), &[profile]).await;
        let source = downloads.path().join("The.Matrix.1999.1080p.BluRay.mkv");
        fs::write(&source, b"movie").unwrap();
        let download = add_download(&state.db, movie_id, profiles[0], 7, &source).await;
        state
            .db
            .execute_unprepared("DROP TABLE settings")
            .await
            .unwrap();

        let summary = run_pending(&state).await;

        assert_eq!(
            summary,
            Summary {
                imported: 0,
                failed: 0
            }
        );
        let stored = db::downloads::find(&state.db, download)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, "completed");
        assert_eq!(
            stored.content_path.as_deref(),
            Some(source.to_string_lossy().as_ref())
        );
        assert!(
            db::movies::files_of(&state.db, movie_id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!library.path().join("The Matrix (1999)").exists());
    }
}
