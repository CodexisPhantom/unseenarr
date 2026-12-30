//! Language profiles, the subtitle settings and the subtitle files of a
//! movie (docs/03-domain-model.md, "Subtitles (M10)"). Subtitle files next
//! to a video are recorded when a library folder is adopted and when a
//! movie is scanned again; nothing on disk is changed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};
use std::path::{Path as FsPath, PathBuf};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use db::DatabaseConnection;
use db::entities::{episode_files, language_profiles, movie_files, movies, shows, subtitles};
use db::secret::Secret;
use db::settings::{SecretSetting, get_bool, get_i64, get_secret, get_string};
use db::subtitles::{Found, ProfileError, Values};
use serde::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::opensubtitles::{OpenSubtitlesClient, hash_file};
use unseenarr_core::permission::Permission;
use unseenarr_core::subtitle::{self, Item, Kind, Profile};
use unseenarr_core::subtitle_provider::{
    self, Match, Quota, SubtitleCandidate as ProviderCandidate, SubtitleError,
    SubtitleKind as ProviderKind, SubtitleProvider, SubtitleQuery,
};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Caller, LibraryRead, Require, SubtitlesManage, ensure_root_folder_access};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::movies::{movie_dir, movie_file_path, root_path};

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "subtitles");
    Problem::internal()
}

/// Where a subtitle discard takes its recycle bin from.
#[derive(Clone, Copy)]
pub(crate) enum DiscardTarget<'a> {
    /// An API request checks the configured bin against the root folders.
    State(&'a AppState),
    /// The importer uses the bin it loaded with its plan.
    Bin(Option<&'a FsPath>),
}

/// The library owner of a video file, for its import history entries.
#[derive(Clone, Copy)]
pub(crate) enum HistoryOwner {
    Movie(i32),
    Show(i32),
}

/// The video file whose subtitle files are discarded.
#[derive(Clone, Copy)]
pub(crate) struct VideoFile<'a> {
    pub target: db::subtitles::Target,
    pub relative_path: &'a str,
    pub added_at: &'a str,
}

#[derive(Debug)]
pub(crate) enum DiscardSubtitlesError {
    Lookup(String),
    UnsafePath(String),
    Discard(io::Error),
}

impl fmt::Display for DiscardSubtitlesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lookup(error) => write!(f, "could not read the subtitles: {error}"),
            Self::UnsafePath(path) => write!(f, "unsafe subtitle path {path}"),
            Self::Discard(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for DiscardSubtitlesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Discard(error) => Some(error),
            Self::Lookup(_) | Self::UnsafePath(_) => None,
        }
    }
}

#[cfg(test)]
static FAIL_NEXT_SUBTITLE_DISCARD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn fail_next_subtitle_discard() {
    FAIL_NEXT_SUBTITLE_DISCARD.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Subtitle files of a video file, checked before the video file is
/// discarded and moved afterwards. The subtitle rows are removed by the
/// foreign key cascade when the video row is deleted. This operation deletes
/// no rows.
pub(crate) struct SubtitleDiscard {
    entries: Vec<PreparedSubtitle>,
    bin: Option<PathBuf>,
}

struct PreparedSubtitle {
    path: PathBuf,
    relative: String,
    root_folder_id: Option<i32>,
    root: Option<String>,
}

struct ResolvedSidecar {
    path: PathBuf,
    root_folder_id: Option<i32>,
    root: Option<String>,
}

enum SidecarLocation {
    Folder(PathBuf),
    Stored {
        dir: Option<PathBuf>,
        root: String,
        root_folder_id: i32,
        roots: Vec<db::entities::root_folders::Model>,
        media_kind: &'static str,
    },
}

impl SidecarLocation {
    fn resolve(&self, video_relative: &str, relative: &str) -> Option<ResolvedSidecar> {
        match self {
            Self::Folder(dir) => movie_file_path(dir, relative).map(|path| ResolvedSidecar {
                path,
                root_folder_id: None,
                root: None,
            }),
            Self::Stored {
                dir,
                root,
                root_folder_id,
                roots,
                media_kind,
            } => {
                let resolved = if *media_kind == db::profiles::SHOW {
                    crate::movies::resolve_episode_sidecar(
                        roots,
                        root,
                        *root_folder_id,
                        dir.as_deref(),
                        video_relative,
                        relative,
                    )
                } else {
                    crate::movies::resolve_movie_sidecar(
                        roots,
                        root,
                        *root_folder_id,
                        dir.as_deref(),
                        video_relative,
                        relative,
                    )
                };
                resolved.map(|resolved| ResolvedSidecar {
                    path: resolved.path,
                    root_folder_id: Some(resolved.root_folder_id),
                    root: Some(resolved.root),
                })
            }
        }
    }
}

impl SubtitleDiscard {
    /// Reads the subtitle rows and import history of `video` and checks every
    /// path and the recycle bin before the caller discards the video file.
    /// History sidecars cover files with no row, such as a second sidecar of
    /// the same language and kind. Paths in `keep` belong to the replacement
    /// file and stay, as do paths a subtitle row of another video file of the
    /// same owner still holds. History entries belong to `video` when they
    /// record its id or are not older than its row.
    pub(crate) async fn prepare(
        db: &DatabaseConnection,
        dir: &FsPath,
        video: VideoFile<'_>,
        history: HistoryOwner,
        keep: &[PathBuf],
        discard: DiscardTarget<'_>,
    ) -> Result<Self, DiscardSubtitlesError> {
        Self::prepare_in(
            db,
            SidecarLocation::Folder(dir.to_path_buf()),
            video,
            history,
            keep,
            discard,
        )
        .await
    }

    /// As [`Self::prepare`], for a video stored by its absolute path under a
    /// movie root folder. Subtitle paths resolve inside the allowed movie
    /// roots and next to the video.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn prepare_stored(
        db: &DatabaseConnection,
        roots: &[db::entities::root_folders::Model],
        root: &str,
        root_folder_id: i32,
        dir: Option<&FsPath>,
        video: VideoFile<'_>,
        history: HistoryOwner,
        keep: &[PathBuf],
        discard: DiscardTarget<'_>,
    ) -> Result<Self, DiscardSubtitlesError> {
        Self::prepare_stored_kind(
            db,
            roots,
            root,
            root_folder_id,
            dir,
            video,
            history,
            keep,
            discard,
            db::profiles::MOVIE,
        )
        .await
    }

    /// As [`Self::prepare_stored`], for an episode file and its show roots.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn prepare_episode_stored(
        db: &DatabaseConnection,
        roots: &[db::entities::root_folders::Model],
        root: &str,
        root_folder_id: i32,
        dir: Option<&FsPath>,
        video: VideoFile<'_>,
        history: HistoryOwner,
        keep: &[PathBuf],
        discard: DiscardTarget<'_>,
    ) -> Result<Self, DiscardSubtitlesError> {
        Self::prepare_stored_kind(
            db,
            roots,
            root,
            root_folder_id,
            dir,
            video,
            history,
            keep,
            discard,
            db::profiles::SHOW,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_stored_kind(
        db: &DatabaseConnection,
        roots: &[db::entities::root_folders::Model],
        root: &str,
        root_folder_id: i32,
        dir: Option<&FsPath>,
        video: VideoFile<'_>,
        history: HistoryOwner,
        keep: &[PathBuf],
        discard: DiscardTarget<'_>,
        media_kind: &'static str,
    ) -> Result<Self, DiscardSubtitlesError> {
        Self::prepare_in(
            db,
            SidecarLocation::Stored {
                dir: dir.map(FsPath::to_path_buf),
                root: root.to_owned(),
                root_folder_id,
                roots: roots.to_vec(),
                media_kind,
            },
            video,
            history,
            keep,
            discard,
        )
        .await
    }

    async fn prepare_in(
        db: &DatabaseConnection,
        location: SidecarLocation,
        video: VideoFile<'_>,
        history: HistoryOwner,
        keep: &[PathBuf],
        discard: DiscardTarget<'_>,
    ) -> Result<Self, DiscardSubtitlesError> {
        let target = video.target;
        let rows = db::subtitles::of_file(db, target)
            .await
            .map_err(|error| DiscardSubtitlesError::Lookup(error.to_string()))?;
        let mut relatives: BTreeMap<String, String> = BTreeMap::new();
        let mut add = |relative: String| {
            relatives
                .entry(platform_path_key(&relative))
                .or_insert(relative);
        };
        for row in rows {
            add(row.relative_path);
        }

        let other_rows = match history {
            HistoryOwner::Movie(movie_id) => db::subtitles::of_movie(db, movie_id).await,
            HistoryOwner::Show(show_id) => db::subtitles::of_show(db, show_id).await,
        }
        .map_err(|error| DiscardSubtitlesError::Lookup(error.to_string()))?;
        let other_owned: HashSet<String> = other_rows
            .into_iter()
            .filter(|row| match target {
                db::subtitles::Target::MovieFile(id) => row.movie_file_id != Some(id),
                db::subtitles::Target::EpisodeFile(id) => row.episode_file_id != Some(id),
            })
            .map(|row| platform_path_key(&row.relative_path))
            .collect();

        let entries = match history {
            HistoryOwner::Movie(movie_id) => db::history::imported(db, movie_id).await,
            HistoryOwner::Show(show_id) => db::history::imported_show(db, show_id).await,
        };
        match entries {
            Ok(entries) => {
                for entry in entries {
                    let Ok(data) = serde_json::from_str::<serde_json::Value>(&entry.data) else {
                        continue;
                    };
                    match data.get("fileId").and_then(serde_json::Value::as_i64) {
                        Some(file_id) if file_id != i64::from(target.file_id()) => continue,
                        Some(_) => {}
                        None if entry.created_at.as_str() < video.added_at => continue,
                        None => {}
                    }
                    if !data["relativePath"]
                        .as_str()
                        .is_some_and(|path| same_name(path, video.relative_path))
                    {
                        continue;
                    }
                    for name in data["sidecars"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|name| name.as_str())
                    {
                        if !one_normal_component(name) {
                            tracing::warn!(
                                file = target.file_id(),
                                name,
                                "skipped an invalid subtitle sidecar name in the import history"
                            );
                            continue;
                        }
                        let relative = match video.relative_path.rsplit_once(['/', '\\']) {
                            Some((folder, _)) => format!("{folder}/{name}"),
                            None => name.to_owned(),
                        };
                        add(relative);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not read the import history for subtitle files");
            }
        }

        let video_relative = video.relative_path.to_owned();
        let keep = keep.to_vec();
        let candidates = tokio::task::spawn_blocking(move || {
            let mut candidates = Vec::new();
            for relative in relatives.into_values() {
                let Some(resolved) = location.resolve(&video_relative, &relative) else {
                    return Err(DiscardSubtitlesError::UnsafePath(relative));
                };
                if other_owned.contains(&platform_path_key(&relative)) {
                    continue;
                }
                if keep.iter().any(|kept| same_path(kept, &resolved.path)) {
                    continue;
                }
                candidates.push(PreparedSubtitle {
                    path: resolved.path,
                    relative,
                    root_folder_id: resolved.root_folder_id,
                    root: resolved.root,
                });
            }
            Ok(candidates)
        })
        .await
        .map_err(|error| DiscardSubtitlesError::Lookup(error.to_string()))??;

        let bin = match discard {
            DiscardTarget::State(state) => crate::recycle_bin::resolve(state)
                .await
                .map_err(DiscardSubtitlesError::Discard)?,
            DiscardTarget::Bin(bin) => {
                if let Some(bin) = bin {
                    crate::recycle_bin::validate_bin(db, bin)
                        .await
                        .map_err(DiscardSubtitlesError::Discard)?;
                }
                bin.map(FsPath::to_path_buf)
            }
        };

        Ok(Self {
            entries: candidates,
            bin,
        })
    }

    /// Whether `path` is one of the prepared subtitle files.
    pub(crate) fn contains(&self, path: &FsPath) -> bool {
        self.entries
            .iter()
            .any(|entry| same_path(&entry.path, path))
    }

    /// Drops prepared files at `keep`, so a replacement sidecar at the same
    /// path is not discarded by the old file's cleanup.
    pub(crate) fn retain_outside(&mut self, keep: &[PathBuf]) {
        self.entries
            .retain(|entry| !keep.iter().any(|kept| same_path(&entry.path, kept)));
    }

    /// The distinct root folders that hold the prepared subtitle files, with
    /// one file path inside each.
    pub(crate) fn roots(&self) -> Vec<(i32, String, PathBuf)> {
        let mut roots: Vec<(i32, String, PathBuf)> = Vec::new();
        for entry in &self.entries {
            let (Some(root_folder_id), Some(root)) = (entry.root_folder_id, &entry.root) else {
                continue;
            };
            if !roots.iter().any(|(id, _, _)| *id == root_folder_id) {
                roots.push((root_folder_id, root.clone(), entry.path.clone()));
            }
        }
        roots
    }

    /// Checks the caller's permission on every distinct root folder that holds
    /// a prepared subtitle file and checks that each root is available.
    pub(crate) async fn ensure_delete_roots(
        &self,
        state: &AppState,
        caller: &Caller,
    ) -> Result<(), Problem> {
        for (root_folder_id, root, path) in self.roots() {
            ensure_root_folder_access(state, caller, Permission::LibraryDelete, root_folder_id)
                .await?;
            crate::recycle_bin::ensure_root_for_source(&root, &path).await?;
        }
        Ok(())
    }

    /// Discards the prepared subtitle files. A file that is already gone is
    /// skipped.
    pub(crate) async fn execute(self) -> Result<(), DiscardSubtitlesError> {
        if self.entries.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        if FAIL_NEXT_SUBTITLE_DISCARD.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(DiscardSubtitlesError::Discard(io::Error::other(
                "injected subtitle discard failure",
            )));
        }
        let bin = self.bin;
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            for entry in self.entries {
                match std::fs::symlink_metadata(&entry.path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                    Ok(_) => {}
                }
                crate::recycle_bin::discard_with(bin.as_deref(), &entry.path, &entry.relative)?;
            }
            Ok(())
        })
        .await
        .map_err(|error| DiscardSubtitlesError::Discard(io::Error::other(error.to_string())))?
        .map_err(DiscardSubtitlesError::Discard)
    }
}

/// The failure after the video file left the disk but its subtitle files
/// could not follow. The stored rows stay so the delete can be retried.
pub(crate) fn subtitle_discard_failed(error: DiscardSubtitlesError) -> Problem {
    tracing::error!(%error, "could not discard the subtitles of a deleted file");
    let mut problem = Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "recycle_bin_discard_failed",
        "Could not discard the files",
    );
    let detail = match crate::recycle_bin::kept_copy_path(&error) {
        Some(path) => format!(
            "The video file was discarded, but a subtitle file could not be fully removed \
             after it was copied. A full copy is kept in the recycle bin at {}. Check \
             permissions and remove the rest of the original, or move the copy back by hand. \
             The stored file rows were kept so the delete can be retried.",
            path.display()
        ),
        None => "The video file was discarded, but its subtitle files could not be moved to the \
                 recycle bin (or removed when the bin is off). The stored file rows were kept so \
                 the delete can be retried. Check the recycle bin path and permissions, then try again."
            .to_owned(),
    };
    problem.detail = Some(detail);
    problem
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn platform_path_key(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    #[cfg(windows)]
    {
        normalized.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        normalized
    }
}

fn same_path(a: &FsPath, b: &FsPath) -> bool {
    platform_path_key(&a.to_string_lossy()) == platform_path_key(&b.to_string_lossy())
}

fn one_normal_component(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return false;
    }
    let mut parts = FsPath::new(name).components();
    matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none()
}

/// What a subtitle is for.
#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleKind {
    Normal,
    /// Hearing impaired (SDH).
    Hi,
    /// Foreign parts only.
    Forced,
}

impl From<SubtitleKind> for Kind {
    fn from(kind: SubtitleKind) -> Self {
        match kind {
            SubtitleKind::Normal => Self::Normal,
            SubtitleKind::Hi => Self::Hi,
            SubtitleKind::Forced => Self::Forced,
        }
    }
}

impl From<Kind> for SubtitleKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Normal => Self::Normal,
            Kind::Hi => Self::Hi,
            Kind::Forced => Self::Forced,
        }
    }
}

/// One wanted subtitle.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct LanguageItem {
    /// A lower case ISO 639-1 code, with an upper case region where it
    /// matters: `en`, `pt-BR`.
    language: String,
    kind: SubtitleKind,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LanguageProfile {
    id: i32,
    name: String,
    /// In order of preference.
    items: Vec<LanguageItem>,
    /// Index into `items`: once that item and every item before it exist,
    /// Unseenarr stops looking. Absent: look for every item.
    cutoff: Option<i32>,
    created_at: String,
    updated_at: String,
}

impl TryFrom<language_profiles::Model> for LanguageProfile {
    type Error = serde_json::Error;

    fn try_from(model: language_profiles::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            id: model.id,
            name: model.name,
            items: serde_json::from_value(model.items)?,
            cutoff: model.cutoff,
            created_at: model.created_at,
            updated_at: model.updated_at,
        })
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewLanguageProfile {
    name: String,
    items: Vec<LanguageItem>,
    #[serde(default)]
    cutoff: Option<i32>,
}

fn profile_error(error: ProfileError) -> Problem {
    match error {
        ProfileError::NotFound => Problem::not_found(),
        ProfileError::NameTaken => {
            Problem::conflict("name_taken", "A language profile has this name")
        }
        ProfileError::InUse => Problem::conflict(
            "profile_in_use",
            "A movie or show uses this language profile; change it first",
        ),
        ProfileError::Db(error) => failed(error),
    }
}

fn response(model: language_profiles::Model) -> Result<LanguageProfile, Problem> {
    model.try_into().map_err(failed)
}

/// Checks the rules and turns the profile into what the database stores.
fn checked(mut profile: NewLanguageProfile) -> Result<Values, Problem> {
    profile.name = profile.name.trim().to_owned();
    subtitle::validate(&Profile {
        name: profile.name.clone(),
        items: profile
            .items
            .iter()
            .map(|item| Item {
                language: item.language.clone(),
                kind: item.kind.into(),
            })
            .collect(),
        cutoff: profile
            .cutoff
            .map(|cutoff| usize::try_from(cutoff).unwrap_or(usize::MAX)),
    })
    .map_err(|(field, message)| Problem::validation(field, &message))?;
    Ok(Values {
        name: profile.name,
        items: serde_json::to_value(profile.items).map_err(failed)?,
        cutoff: profile.cutoff,
    })
}

async fn load_profile(state: &AppState, id: i32) -> Result<language_profiles::Model, Problem> {
    db::subtitles::find_profile(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// A language profile id that must exist, for the field `field`.
async fn check_profile(state: &AppState, id: i32, field: &str) -> Result<(), Problem> {
    db::subtitles::find_profile(&state.db, id)
        .await
        .map_err(failed)?
        .map(|_| ())
        .ok_or_else(|| Problem::validation(field, "must be the id of a language profile"))
}

/// Every language profile, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v1/language-profiles",
    tag = "subtitles",
    responses(
        (status = 200, description = "The profiles", body = Vec<LanguageProfile>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_language_profiles(
    _: Require<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<LanguageProfile>>, Problem> {
    db::subtitles::list_profiles(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .map(response)
        .collect::<Result<_, _>>()
        .map(Json)
}

/// Creates a language profile. The items are the wanted subtitles in order;
/// the cutoff is the index of one of them.
#[utoipa::path(
    post,
    path = "/api/v1/language-profiles",
    tag = "subtitles",
    request_body = NewLanguageProfile,
    responses(
        (status = 201, description = "The new profile", body = LanguageProfile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewLanguageProfile>,
) -> Result<(StatusCode, Json<LanguageProfile>), Problem> {
    let created = db::subtitles::create_profile(&state.db, checked(body)?)
        .await
        .map_err(profile_error)?;
    let event = Event::new("language_profile.created")
        .target("language_profile", created.id)
        .data(json!({ "name": created.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(response(created)?)))
}

/// Replaces a language profile. The result must satisfy the same rules as a
/// new profile.
#[utoipa::path(
    put,
    path = "/api/v1/language-profiles/{id}",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Profile id")),
    request_body = NewLanguageProfile,
    responses(
        (status = 200, description = "The changed profile", body = LanguageProfile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such profile", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<NewLanguageProfile>,
) -> Result<Json<LanguageProfile>, Problem> {
    let before = response(load_profile(&state, id).await?)?;
    let updated = db::subtitles::update_profile(&state.db, id, checked(body)?)
        .await
        .map_err(profile_error)?;
    let after = response(updated)?;
    let changed = Changes::new()
        .field("name", &before.name, &after.name)
        .field("items", &before.items, &after.items)
        .field("cutoff", before.cutoff, after.cutoff);
    let event = Event::new("language_profile.updated")
        .target("language_profile", id)
        .data(changed.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// Deletes a language profile that no movie uses. When it is the default
/// profile, the default is cleared.
#[utoipa::path(
    delete,
    path = "/api/v1/language-profiles/{id}",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Profile id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such profile", body = Problem),
        (status = 409, description = "A movie uses the profile", body = Problem),
    )
)]
pub async fn delete_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let current = load_profile(&state, id).await?;
    db::subtitles::delete_profile(&state.db, id)
        .await
        .map_err(profile_error)?;
    let event = Event::new("language_profile.deleted")
        .target("language_profile", id)
        .data(json!({ "name": current.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The subtitle settings (docs/10-configuration.md).
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleSettings {
    /// The language profile of a new movie. Absent: new movies want no
    /// subtitles.
    default_profile_id: Option<i32>,
    /// The lowest score a candidate may have to be downloaded.
    minimum_score: i32,
    /// Machine and AI translated subtitles are not downloaded.
    exclude_machine_translated: bool,
    /// An API key is stored and readable.
    has_api_key: bool,
    /// A key is stored but cannot be decrypted: enter it again.
    api_key_must_be_reentered: bool,
    /// An OpenSubtitles username and password are stored.
    has_credentials: bool,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They are
    /// read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleSettingsPatch {
    /// `null` clears the default profile.
    #[serde(default, deserialize_with = "nullable_profile_id")]
    #[schema(value_type = Option<i32>, nullable = true)]
    default_profile_id: Option<Option<i32>>,
    /// 0 to 100. Absent keeps the stored value.
    minimum_score: Option<i32>,
    /// Absent keeps the stored value.
    exclude_machine_translated: Option<bool>,
    /// A new key. Absent keeps the stored one.
    api_key: Option<String>,
    /// A new username. Absent keeps the stored one.
    username: Option<String>,
    /// A new password. Absent keeps the stored one.
    password: Option<String>,
}

/// The settings fields and the keys that hold them, in the order a change
/// is refused in.
const FIELDS: [(&str, &str); 6] = [
    ("defaultProfileId", db::subtitles::DEFAULT_PROFILE_KEY),
    ("minimumScore", MINIMUM_SCORE_KEY),
    ("excludeMachineTranslated", EXCLUDE_MACHINE_KEY),
    ("apiKey", API_KEY),
    ("username", USERNAME_KEY),
    ("password", PASSWORD_KEY),
];

/// Tells an absent field from a `null` one.
fn nullable_profile_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<i32>>, D::Error> {
    Option::<i32>::deserialize(deserializer).map(Some)
}

/// The settings as the API returns them.
async fn settings_view(state: &AppState) -> Result<SubtitleSettings, Problem> {
    let key = stored_secret(state, API_KEY).await?;
    Ok(SubtitleSettings {
        default_profile_id: default_profile_id(state).await?,
        minimum_score: minimum_score(state).await,
        exclude_machine_translated: exclude_machine_translated(state).await,
        has_api_key: matches!(key, Some(SecretSetting::Set(_))),
        api_key_must_be_reentered: matches!(key, Some(SecretSetting::MustReenter)),
        has_credentials: matches!(
            (
                stored_secret(state, USERNAME_KEY).await?,
                stored_secret(state, PASSWORD_KEY).await?
            ),
            (Some(SecretSetting::Set(_)), Some(SecretSetting::Set(_)))
        ),
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The subtitle settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/subtitles",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = SubtitleSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<SubtitleSettings>, Problem> {
    Ok(Json(settings_view(&state).await?))
}

/// Changes the subtitle settings. `null` clears the default profile; an
/// absent field keeps its stored value.
#[utoipa::path(
    put,
    path = "/api/v1/settings/subtitles",
    tag = "settings",
    request_body = SubtitleSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = SubtitleSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<SubtitleSettingsPatch>,
) -> Result<Json<SubtitleSettings>, Problem> {
    // A setting the environment sets is read-only, whatever the patch also
    // holds: refuse the whole change before anything is written.
    let api_key_sent = body.api_key.is_some();
    let username_sent = body.username.is_some();
    let password_sent = body.password.is_some();
    let sent = [
        body.default_profile_id.is_some(),
        body.minimum_score.is_some(),
        body.exclude_machine_translated.is_some(),
        api_key_sent,
        username_sent,
        password_sent,
    ];
    for ((_, key), sent) in FIELDS.iter().zip(sent) {
        if sent && state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
    }
    // Validate before writing, so a refused change writes nothing at all.
    if let Some(Some(id)) = body.default_profile_id {
        check_profile(&state, id, "defaultProfileId").await?;
    }
    if let Some(score) = body.minimum_score
        && !(0..=100).contains(&score)
    {
        return Err(Problem::validation(
            "minimumScore",
            "must be between 0 and 100",
        ));
    }
    let before_api_key = if api_key_sent {
        stored_secret(&state, API_KEY).await?
    } else {
        None
    };
    let before_username = if username_sent {
        stored_secret(&state, USERNAME_KEY).await?
    } else {
        None
    };
    let before_password = if password_sent {
        stored_secret(&state, PASSWORD_KEY).await?
    } else {
        None
    };
    let before = settings_view(&state).await?;
    match body.default_profile_id {
        Some(Some(id)) => {
            db::settings::set_i64(&state.db, db::subtitles::DEFAULT_PROFILE_KEY, id.into())
                .await
                .map_err(failed)?;
        }
        Some(None) => db::settings::remove(&state.db, db::subtitles::DEFAULT_PROFILE_KEY)
            .await
            .map_err(failed)?,
        None => {}
    }
    if let Some(score) = body.minimum_score {
        db::settings::set_i64(&state.db, MINIMUM_SCORE_KEY, score.into())
            .await
            .map_err(failed)?;
    }
    if let Some(exclude) = body.exclude_machine_translated {
        db::settings::set_bool(&state.db, EXCLUDE_MACHINE_KEY, exclude)
            .await
            .map_err(failed)?;
    }
    for (key, value) in [
        (API_KEY, body.api_key),
        (USERNAME_KEY, body.username),
        (PASSWORD_KEY, body.password),
    ] {
        match value {
            Some(value) if value.trim().is_empty() => {
                db::settings::remove(&state.db, key).await.map_err(failed)?
            }
            Some(value) => {
                db::settings::set_secret(
                    &state.db,
                    &state.secrets,
                    key,
                    &Secret::new(value.trim()),
                )
                .await
                .map_err(failed)?;
            }
            None => {}
        }
    }
    let after = settings_view(&state).await?;
    let api_key_changed = api_key_sent && before_api_key != stored_secret(&state, API_KEY).await?;
    let username_changed =
        username_sent && before_username != stored_secret(&state, USERNAME_KEY).await?;
    let password_changed =
        password_sent && before_password != stored_secret(&state, PASSWORD_KEY).await?;
    let mut changes = Changes::new()
        .field(
            "defaultProfileId",
            before.default_profile_id,
            after.default_profile_id,
        )
        .field("minimumScore", before.minimum_score, after.minimum_score)
        .field(
            "excludeMachineTranslated",
            before.exclude_machine_translated,
            after.exclude_machine_translated,
        );
    if api_key_changed {
        changes = changes.secret("apiKey");
    }
    if username_changed {
        changes = changes.secret("username");
    }
    if password_changed {
        changes = changes.secret("password");
    }
    let event = Event::new("setting.updated")
        .target("setting", "subtitles")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// A subtitle file of a movie file or an episode file. Exactly one of
/// the two file ids is set.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Subtitle {
    id: i32,
    movie_file_id: Option<i32>,
    episode_file_id: Option<i32>,
    /// `en`, `pt-BR`, or `und` when the file name has no language.
    language: String,
    kind: String,
    /// Relative to the folder of the video file.
    relative_path: String,
    /// `opensubtitles` for a downloaded subtitle. Absent for a file that was
    /// found next to the video.
    provider: Option<String>,
    score: Option<i32>,
    added_at: String,
}

impl From<subtitles::Model> for Subtitle {
    fn from(row: subtitles::Model) -> Self {
        Self {
            id: row.id,
            movie_file_id: row.movie_file_id,
            episode_file_id: row.episode_file_id,
            language: row.language,
            kind: row.kind,
            relative_path: row.relative_path,
            provider: row.provider,
            score: row.score,
            added_at: row.added_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieSubtitles {
    /// The movie's language profile. Absent: no subtitles are wanted.
    language_profile_id: Option<i32>,
    subtitles: Vec<Subtitle>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieLanguageProfile {
    /// `null` clears the profile: no subtitles are wanted.
    language_profile_id: Option<i32>,
}

async fn load_movie(state: &AppState, id: i32) -> Result<movies::Model, Problem> {
    Ok(db::movies::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?
        .model)
}

async fn movie_subtitles(state: &AppState, id: i32) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(state, id).await?;
    let rows = db::subtitles::of_movie(&state.db, id)
        .await
        .map_err(failed)?;
    Ok(Json(MovieSubtitles {
        language_profile_id: movie.language_profile_id,
        subtitles: rows.into_iter().map(Subtitle::from).collect(),
    }))
}

/// The movie's language profile and the subtitle files of all its video
/// files.
#[utoipa::path(
    get,
    path = "/api/v1/movies/{id}/subtitles",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Movie id")),
    responses(
        (status = 200, description = "The subtitles", body = MovieSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
    )
)]
pub async fn list_movie_subtitles(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryRead,
        movie.root_folder_id,
    )
    .await?;
    movie_subtitles(&state, id).await
}

/// Sets or clears the language profile of a movie.
#[utoipa::path(
    put,
    path = "/api/v1/movies/{id}/language-profile",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Movie id")),
    request_body = MovieLanguageProfile,
    responses(
        (status = 200, description = "The movie's subtitles after the change", body = MovieSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
        (status = 422, description = "No such language profile", body = Problem),
    )
)]
pub async fn set_movie_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<MovieLanguageProfile>,
) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        movie.root_folder_id,
    )
    .await?;
    if let Some(profile_id) = body.language_profile_id {
        check_profile(&state, profile_id, "languageProfileId").await?;
    }
    db::subtitles::set_movie_profile(&state.db, id, body.language_profile_id)
        .await
        .map_err(failed)?;
    let changes = Changes::new().field(
        "languageProfileId",
        movie.language_profile_id,
        body.language_profile_id,
    );
    let event = Event::new("movie.language_profile_changed")
        .target("movie", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    movie_subtitles(&state, id).await
}

/// Looks for subtitle files next to the video files of a movie, and records
/// them. A subtitle whose file is gone is forgotten; one that came from a
/// provider is left alone. Nothing on disk changes.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/subtitles/scan",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Movie id")),
    responses(
        (status = 200, description = "The subtitles after the scan", body = MovieSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
    )
)]
pub async fn scan_subtitles(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        movie.root_folder_id,
    )
    .await?;
    scan_movie(&state, &movie).await?;
    movie_subtitles(&state, id).await
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowSubtitles {
    /// The show's language profile. Absent: no subtitles are wanted.
    language_profile_id: Option<i32>,
    subtitles: Vec<Subtitle>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowLanguageProfile {
    /// `null` clears the profile: no subtitles are wanted.
    language_profile_id: Option<i32>,
}

async fn load_show(state: &AppState, id: i32) -> Result<shows::Model, Problem> {
    db::shows::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

async fn show_subtitles(state: &AppState, id: i32) -> Result<Json<ShowSubtitles>, Problem> {
    let show = load_show(state, id).await?;
    let rows = db::subtitles::of_show(&state.db, id)
        .await
        .map_err(failed)?;
    Ok(Json(ShowSubtitles {
        language_profile_id: show.language_profile_id,
        subtitles: rows.into_iter().map(Subtitle::from).collect(),
    }))
}

/// The show's language profile and the subtitle files of all its episode
/// files.
#[utoipa::path(
    get,
    path = "/api/v1/shows/{id}/subtitles",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Show id")),
    responses(
        (status = 200, description = "The subtitles", body = ShowSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
    )
)]
pub async fn list_show_subtitles(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<ShowSubtitles>, Problem> {
    let show = load_show(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryRead,
        show.root_folder_id,
    )
    .await?;
    show_subtitles(&state, id).await
}

/// Sets or clears the language profile of a show.
#[utoipa::path(
    put,
    path = "/api/v1/shows/{id}/language-profile",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Show id")),
    request_body = ShowLanguageProfile,
    responses(
        (status = 200, description = "The show's subtitles after the change", body = ShowSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
        (status = 422, description = "No such language profile", body = Problem),
    )
)]
pub async fn set_show_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<ShowLanguageProfile>,
) -> Result<Json<ShowSubtitles>, Problem> {
    let show = load_show(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        show.root_folder_id,
    )
    .await?;
    if let Some(profile_id) = body.language_profile_id {
        check_profile(&state, profile_id, "languageProfileId").await?;
    }
    db::subtitles::set_show_profile(&state.db, id, body.language_profile_id)
        .await
        .map_err(failed)?;
    let changes = Changes::new().field(
        "languageProfileId",
        show.language_profile_id,
        body.language_profile_id,
    );
    let event = Event::new("show.language_profile_changed")
        .target("show", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    show_subtitles(&state, id).await
}

/// Looks for subtitle files next to the episode files of a show, and
/// records them. A subtitle whose file is gone is forgotten; one that came
/// from a provider is left alone. Nothing on disk changes.
#[utoipa::path(
    post,
    path = "/api/v1/shows/{id}/subtitles/scan",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Show id")),
    responses(
        (status = 200, description = "The subtitles after the scan", body = ShowSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
    )
)]
pub async fn scan_show_subtitles(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<ShowSubtitles>, Problem> {
    let show = load_show(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        show.root_folder_id,
    )
    .await?;
    scan_show(&state, &show).await?;
    show_subtitles(&state, id).await
}

/// Query of the manual candidate search. Both fields are optional: absent
/// means every language or kind the provider offers for the file.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleSearchParams {
    /// A language code such as `en` or `pt-BR`.
    language: Option<String>,
    kind: Option<SubtitleKind>,
}

/// One candidate of a manual search, with the score it would get
/// (docs/08-integrations.md, "Which subtitle is chosen"). Unlike the
/// automatic fetch, a manual search lists every candidate, including ones
/// below the minimum score and machine translations.
#[derive(Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleCandidate {
    /// The provider's id, to give to the download route.
    provider_id: String,
    language: String,
    kind: SubtitleKind,
    release: String,
    score: i32,
    hash_match: bool,
    trusted: bool,
    download_count: u64,
    rating: f64,
    machine_translated: bool,
}

fn candidate_view(candidate: &ProviderCandidate, score: i32) -> SubtitleCandidate {
    SubtitleCandidate {
        provider_id: candidate.id.clone(),
        language: candidate.language.clone(),
        kind: match candidate.kind {
            ProviderKind::Normal => SubtitleKind::Normal,
            ProviderKind::HearingImpaired => SubtitleKind::Hi,
            ProviderKind::Forced => SubtitleKind::Forced,
        },
        release: candidate.release.clone(),
        score,
        hash_match: candidate.hash_match,
        trusted: candidate.trusted,
        download_count: candidate.download_count,
        rating: candidate.rating,
        machine_translated: candidate.machine_translated,
    }
}

/// What a manual download asks for: one candidate of a search, named by the
/// language and kind the search showed for it.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSubtitle {
    /// The candidate's `providerId` from a search.
    provider_id: String,
    /// A language code such as `en` or `pt-BR`.
    language: String,
    kind: SubtitleKind,
}

async fn load_movie_file(
    state: &AppState,
    movie_id: i32,
    file_id: i32,
) -> Result<movie_files::Model, Problem> {
    db::movies::find_file(&state.db, movie_id, file_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

fn checked_language(language: &str) -> Result<(), Problem> {
    if subtitle::is_language_code(language) {
        Ok(())
    } else {
        Err(Problem::validation(
            "language",
            "must be a language code such as `en` or `pt-BR`",
        ))
    }
}

fn subtitle_exists() -> Problem {
    Problem::conflict(
        "subtitle_exists",
        "The file already has a subtitle for this language and kind",
    )
}

fn outside_show_folder() -> Problem {
    let mut problem = Problem::conflict(
        "subtitles_outside_show_folder",
        "Subtitles are not managed for files outside the show folder",
    );
    problem.detail = Some("subtitles are not managed for files outside the show folder".to_owned());
    problem
}

fn outside_movie_folder() -> Problem {
    let mut problem = Problem::conflict(
        "subtitles_outside_movie_folder",
        "Subtitles are not managed for files outside the movie folder",
    );
    problem.detail =
        Some("subtitles are not managed for files outside the movie folder".to_owned());
    problem
}

/// The movie folder of `movie`, refusing a file stored outside it.
async fn movie_file_folder(
    state: &AppState,
    movie: &movies::Model,
    file: &movie_files::Model,
) -> Result<PathBuf, Problem> {
    let Some(dir) = movie_dir_for(state, movie).await.map_err(failed)? else {
        return Err(failed("the movie folder is not a valid path"));
    };
    if movie_file_path(&dir, &file.relative_path).is_none() {
        return Err(outside_movie_folder());
    }
    Ok(dir)
}

/// The file name of `file` and the match a candidate is scored against. A
/// movie is searched by its TMDB id, so the id points always count.
fn video_name(file: &movie_files::Model) -> &str {
    file.relative_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&file.relative_path)
}

/// Searches the provider for one movie file. The caller filters the answer
/// by language and kind; the provider parameters already ask for them.
async fn search_candidates(
    state: &AppState,
    movie: &movies::Model,
    file: &movie_files::Model,
    language: Option<&str>,
    kind: Option<Kind>,
) -> Result<Vec<ProviderCandidate>, Problem> {
    let client = provider(state)
        .await
        .map_err(|detail| subtitle_provider_not_configured(&detail))?;
    let query = SubtitleQuery {
        tmdb_id: Some(movie.tmdb_id),
        imdb_id: movie.imdb_id.clone(),
        title: movie.title.clone(),
        year: Some(movie.year),
        season_number: None,
        episode_number: None,
        languages: language.map_or_else(Vec::new, |l| vec![l.to_owned()]),
        kinds: kind.map_or_else(Vec::new, |k| vec![provider_kind(k)]),
        hash: video_hash(state, movie, file).await,
        file_name: Some(video_name(file).to_owned()),
    };
    match client.search(&query).await {
        Ok(candidates) => Ok(candidates),
        Err(error @ SubtitleError::Unauthorized) => {
            save_quota(state, client.quota()).await;
            Err(subtitle_problem(error))
        }
        Err(error) => Err(subtitle_problem(error)),
    }
}

/// The hash of the video file, when it is there to hash. A missing or unreadable
/// file does not stop a search by TMDB id.
async fn video_hash(
    state: &AppState,
    movie: &movies::Model,
    file: &movie_files::Model,
) -> Option<String> {
    let dir = movie_dir_for(state, movie).await.ok().flatten()?;
    let video = movie_file_path(&dir, &file.relative_path)?;
    if !tokio::fs::try_exists(&video).await.unwrap_or(false) {
        return None;
    }
    match tokio::task::spawn_blocking(move || hash_file(&video)).await {
        Ok(Ok(hash)) => hash,
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not hash the video file for a subtitle search");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "could not hash the video file for a subtitle search");
            None
        }
    }
}

/// Searches the provider for the candidates of one movie file, every one of
/// them with its score, best first. A manual choice may go below the minimum
/// score and may be a machine translation.
#[utoipa::path(
    get,
    path = "/api/v1/movies/{id}/files/{fid}/subtitles/search",
    tag = "subtitles",
    params(
        ("id" = i32, Path, description = "Movie id"),
        ("fid" = i32, Path, description = "Movie file id"),
        SubtitleSearchParams,
    ),
    responses(
        (status = 200, description = "The candidates, best score first", body = Vec<SubtitleCandidate>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie or file", body = Problem),
        (status = 409, description = "The file is outside the movie folder (`subtitles_outside_movie_folder`), or the subtitle provider is not configured", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
        (status = 502, description = "The subtitle provider failed", body = Problem),
    )
)]
pub async fn search_movie_subtitles(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    Path((id, fid)): Path<(i32, i32)>,
    Query(params): Query<SubtitleSearchParams>,
) -> Result<Json<Vec<SubtitleCandidate>>, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        movie.root_folder_id,
    )
    .await?;
    let file = load_movie_file(&state, id, fid).await?;
    if let Some(language) = &params.language {
        checked_language(language)?;
    }
    let _dir = movie_file_folder(&state, &movie, &file).await?;
    let kind: Option<Kind> = params.kind.map(Into::into);
    let candidates =
        search_candidates(&state, &movie, &file, params.language.as_deref(), kind).await?;
    let name = video_name(&file);
    let mut views: Vec<SubtitleCandidate> = candidates
        .iter()
        .filter(|candidate| {
            params
                .language
                .as_deref()
                .is_none_or(|language| candidate.language.eq_ignore_ascii_case(language))
                && kind.is_none_or(|kind| candidate.kind == provider_kind(kind))
        })
        .map(|candidate| {
            let score = subtitle_provider::score(
                candidate,
                Match {
                    video_name: name,
                    by_id: true,
                },
            );
            candidate_view(candidate, score)
        })
        .collect();
    views.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| right.download_count.cmp(&left.download_count))
            .then_with(|| left.provider_id.cmp(&right.provider_id))
    });
    Ok(Json(views))
}

/// Downloads one candidate of a manual search for a movie file and records
/// it. The candidate is looked up again with its language and kind, so those
/// must be the ones the search showed. A subtitle the file already has is
/// kept: the download is refused with 409 before any quota is spent, and the
/// file is never overwritten.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/files/{fid}/subtitles/download",
    tag = "subtitles",
    params(
        ("id" = i32, Path, description = "Movie id"),
        ("fid" = i32, Path, description = "Movie file id"),
    ),
    request_body = DownloadSubtitle,
    responses(
        (status = 201, description = "The downloaded subtitle", body = Subtitle),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie or file", body = Problem),
        (status = 409, description = "The file is outside the movie folder (`subtitles_outside_movie_folder`), the file already has this subtitle, or the subtitle provider is not configured", body = Problem),
        (status = 422, description = "Validation failed, or the candidate is not for this language and kind", body = Problem),
        (status = 429, description = "The subtitle download quota is used up until the reset time in the detail", body = Problem),
        (status = 502, description = "The subtitle provider failed", body = Problem),
    )
)]
pub async fn download_movie_subtitle(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, fid)): Path<(i32, i32)>,
    Json(body): Json<DownloadSubtitle>,
) -> Result<(StatusCode, Json<Subtitle>), Problem> {
    let movie = load_movie(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        movie.root_folder_id,
    )
    .await?;
    let file = load_movie_file(&state, id, fid).await?;
    checked_language(&body.language)?;
    let dir = movie_file_folder(&state, &movie, &file).await?;
    let provider_id = body.provider_id.trim();
    if provider_id.is_empty() {
        return Err(Problem::validation("providerId", "must not be empty"));
    }
    let kind: Kind = body.kind.into();

    let candidates =
        search_candidates(&state, &movie, &file, Some(&body.language), Some(kind)).await?;
    let Some(candidate) = candidates.iter().find(|candidate| {
        candidate.id == provider_id
            && candidate.language.eq_ignore_ascii_case(&body.language)
            && candidate.kind == provider_kind(kind)
    }) else {
        return Err(Problem::validation(
            "providerId",
            "is not a candidate for this file, language and kind",
        ));
    };
    let candidate = candidate.clone();

    // One download at a time, as for the automatic fetch: the quota in the
    // settings is one snapshot, and two downloads would spend it twice.
    let _running = FETCH_LOCK.lock().await;
    if db::subtitles::find_for_movie_file(&state.db, file.id, &candidate.language, kind)
        .await
        .map_err(failed)?
        .is_some()
    {
        return Err(subtitle_exists());
    }
    let client = provider(&state)
        .await
        .map_err(|detail| subtitle_provider_not_configured(&detail))?;
    let downloaded = match client.download(&candidate.id).await {
        Ok(downloaded) => downloaded,
        Err(SubtitleError::QuotaExhausted { resets_at }) => {
            save_quota(
                &state,
                Some(Quota {
                    remaining: 0,
                    resets_at: Some(resets_at),
                }),
            )
            .await;
            return Err(subtitle_problem(SubtitleError::QuotaExhausted {
                resets_at,
            }));
        }
        Err(error @ SubtitleError::Unauthorized) => {
            save_quota(&state, client.quota()).await;
            return Err(subtitle_problem(error));
        }
        Err(error) => return Err(subtitle_problem(error)),
    };
    save_quota(&state, downloaded.quota).await;

    let score = subtitle_provider::score(
        &candidate,
        Match {
            video_name: video_name(&file),
            by_id: true,
        },
    );
    let relative = subtitle_relative_path(
        &file.relative_path,
        &candidate.language,
        kind,
        &downloaded.extension,
    );
    let Some(target) = movie_file_path(&dir, &relative) else {
        return Err(failed("the subtitle path is not a valid path"));
    };
    let bytes = downloaded.bytes;
    let written_path = target.clone();
    let written = tokio::task::spawn_blocking(move || write_subtitle(&target, &bytes))
        .await
        .map_err(failed)?
        .map_err(failed)?;
    if !written {
        return Err(subtitle_exists());
    }
    let recorded = db::subtitles::insert_provider(
        &state.db,
        db::subtitles::Downloaded {
            target: db::subtitles::Target::MovieFile(file.id),
            language: candidate.language.clone(),
            kind,
            relative_path: relative,
            provider: PROVIDER.to_owned(),
            provider_id: candidate.id.clone(),
            score,
        },
    )
    .await;
    match recorded {
        Ok(true) => {}
        Ok(false) => {
            if let Err(remove) = tokio::fs::remove_file(&written_path).await {
                tracing::warn!(%remove, "could not remove a subtitle that was not recorded");
            }
            return Err(subtitle_exists());
        }
        Err(error) => {
            if let Err(remove) = tokio::fs::remove_file(&written_path).await {
                tracing::warn!(%remove, "could not remove a subtitle that has no row");
            }
            return Err(failed(error));
        }
    }
    let row = db::subtitles::find_for_movie_file(&state.db, file.id, &candidate.language, kind)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the downloaded subtitle has no row"))?;
    let event = Event::new("subtitle.downloaded")
        .target("subtitle", row.id)
        .data(json!({
            "libraryId": library_id,
            "movieId": id,
            "movieFileId": file.id,
            "language": candidate.language,
            "kind": kind.as_str(),
            "providerId": candidate.id,
            "score": score,
        }));
    let actor = Actor::of(&state, &caller).await;
    record(&state, &actor, &ip, event).await;
    crate::events::emit(
        &state,
        "subtitle.downloaded",
        json!({
            "subtitleId": row.id,
            "libraryId": library_id,
            "movieId": id,
            "movieFileId": file.id,
            "language": candidate.language,
            "kind": kind.as_str(),
            "providerId": candidate.id,
            "score": score,
        }),
        &actor.event_actor(),
        Some(&format!("subtitle:{}", row.id)),
    )
    .await;
    Ok((StatusCode::CREATED, Json(Subtitle::from(row))))
}

/// Deletes a subtitle of a movie: the file is discarded as a deleted movie
/// file is (docs/09-filesystem.md: into the recycle bin when one is set, or
/// erased when it is not), and the row goes with it. A file that is already
/// gone only loses its row.
#[utoipa::path(
    delete,
    path = "/api/v1/movies/{id}/subtitles/{sid}",
    tag = "subtitles",
    params(
        ("id" = i32, Path, description = "Movie id"),
        ("sid" = i32, Path, description = "Subtitle id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie or subtitle", body = Problem),
        (status = 409, description = "The subtitle file is outside the library folders (`file_outside_library`)", body = Problem),
    )
)]
pub async fn delete_movie_subtitle(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, sid)): Path<(i32, i32)>,
) -> Result<StatusCode, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        movie.root_folder_id,
    )
    .await?;
    let row = db::subtitles::find(&state.db, sid)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    // A subtitle of another movie (or of an episode file) is not found here.
    let Some(movie_file_id) = row.movie_file_id else {
        return Err(Problem::not_found());
    };
    let parent = load_movie_file(&state, id, movie_file_id).await?;

    let root = root_path(&state, &movie).await?;
    let dir = movie_dir(&root, &movie.folder_name);
    let roots = db::root_folders::list(&state.db).await.map_err(failed)?;
    let root_folder_id = movie.root_folder_id;
    let resolve_root = root.clone();
    let resolve_dir = dir.clone();
    let video_relative = parent.relative_path.clone();
    let sidecar_relative = row.relative_path.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        crate::movies::resolve_movie_sidecar(
            &roots,
            &resolve_root,
            root_folder_id,
            resolve_dir.as_deref(),
            &video_relative,
            &sidecar_relative,
        )
    })
    .await
    .map_err(|error| failed(error.to_string()))?
    .ok_or_else(|| crate::movies::file_outside_library(&row.relative_path))?;
    if resolved.root_folder_id != movie.root_folder_id {
        ensure_root_folder_access(
            &state,
            &caller,
            Permission::SubtitlesManage,
            resolved.root_folder_id,
        )
        .await?;
    }
    crate::recycle_bin::ensure_root_for_source(&resolved.root, &resolved.path).await?;
    if tokio::fs::try_exists(&resolved.path)
        .await
        .map_err(failed)?
    {
        crate::recycle_bin::discard_in_root(
            &state,
            &resolved.root,
            resolved.path,
            &row.relative_path,
        )
        .await?;
    }
    let data = json!({
        "movieId": id,
        "language": row.language,
        "kind": row.kind,
        "relativePath": row.relative_path,
    });
    if !db::subtitles::delete(&state.db, sid)
        .await
        .map_err(failed)?
    {
        return Err(Problem::not_found());
    }
    let event = Event::new("subtitle.deleted")
        .target("subtitle", sid)
        .data(data);
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn load_episode_file(
    state: &AppState,
    show_id: i32,
    file_id: i32,
) -> Result<episode_files::Model, Problem> {
    db::shows::files_of(&state.db, show_id)
        .await
        .map_err(failed)?
        .into_iter()
        .find(|file| file.id == file_id)
        .ok_or_else(Problem::not_found)
}

/// The file name of an episode file, for scoring and hashing.
fn episode_video_name(file: &episode_files::Model) -> &str {
    file.relative_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&file.relative_path)
}

/// The hash of an episode file, when it is there to hash.
async fn episode_video_hash(
    state: &AppState,
    show: &shows::Model,
    file: &episode_files::Model,
) -> Option<String> {
    let dir = show_dir_for(state, show).await.ok().flatten()?;
    let video = movie_file_path(&dir, &file.relative_path)?;
    if !tokio::fs::try_exists(&video).await.unwrap_or(false) {
        return None;
    }
    match tokio::task::spawn_blocking(move || hash_file(&video)).await {
        Ok(Ok(hash)) => hash,
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not hash the video file for a subtitle search");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "could not hash the video file for a subtitle search");
            None
        }
    }
}

/// Searches the provider for one episode file. The query names the show
/// and, when the file covers a known episode, its season and episode
/// number, so the provider does not answer with another episode's
/// subtitles.
async fn search_episode_candidates(
    state: &AppState,
    show: &shows::Model,
    file: &episode_files::Model,
    language: Option<&str>,
    kind: Option<Kind>,
) -> Result<Vec<ProviderCandidate>, Problem> {
    let client = provider(state)
        .await
        .map_err(|detail| subtitle_provider_not_configured(&detail))?;
    let first_episode = db::shows::episodes_of_file(&state.db, file.id)
        .await
        .map_err(failed)?
        .into_iter()
        .next();
    let query = SubtitleQuery {
        tmdb_id: show.tmdb_id,
        imdb_id: show.imdb_id.clone(),
        title: show.title.clone(),
        year: Some(show.year),
        season_number: first_episode.as_ref().map(|episode| episode.season_number),
        episode_number: first_episode.as_ref().map(|episode| episode.episode_number),
        languages: language.map_or_else(Vec::new, |l| vec![l.to_owned()]),
        kinds: kind.map_or_else(Vec::new, |k| vec![provider_kind(k)]),
        hash: episode_video_hash(state, show, file).await,
        file_name: Some(episode_video_name(file).to_owned()),
    };
    match client.search(&query).await {
        Ok(candidates) => Ok(candidates),
        Err(error @ SubtitleError::Unauthorized) => {
            save_quota(state, client.quota()).await;
            Err(subtitle_problem(error))
        }
        Err(error) => Err(subtitle_problem(error)),
    }
}

/// Searches the provider for the candidates of one episode file, every one
/// of them with its score, best first.
#[utoipa::path(
    get,
    path = "/api/v1/shows/{id}/files/{fid}/subtitles/search",
    tag = "subtitles",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("fid" = i32, Path, description = "Episode file id"),
        SubtitleSearchParams,
    ),
    responses(
        (status = 200, description = "The candidates, best score first", body = Vec<SubtitleCandidate>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or file", body = Problem),
        (status = 409, description = "The subtitle provider is not configured", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
        (status = 502, description = "The subtitle provider failed", body = Problem),
    )
)]
pub async fn search_episode_subtitles(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    Path((id, fid)): Path<(i32, i32)>,
    Query(params): Query<SubtitleSearchParams>,
) -> Result<Json<Vec<SubtitleCandidate>>, Problem> {
    let show = load_show(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        show.root_folder_id,
    )
    .await?;
    let file = load_episode_file(&state, id, fid).await?;
    if let Some(language) = &params.language {
        checked_language(language)?;
    }
    let Some(dir) = show_dir_for(&state, &show).await? else {
        return Err(failed("the show folder is not a valid path"));
    };
    if movie_file_path(&dir, &file.relative_path).is_none() {
        return Err(outside_show_folder());
    }
    let kind: Option<Kind> = params.kind.map(Into::into);
    let candidates =
        search_episode_candidates(&state, &show, &file, params.language.as_deref(), kind).await?;
    let name = episode_video_name(&file);
    let by_id = show.tmdb_id.is_some() || show.imdb_id.is_some();
    let mut views: Vec<SubtitleCandidate> = candidates
        .iter()
        .filter(|candidate| {
            params
                .language
                .as_deref()
                .is_none_or(|language| candidate.language.eq_ignore_ascii_case(language))
                && kind.is_none_or(|kind| candidate.kind == provider_kind(kind))
        })
        .map(|candidate| {
            let score = subtitle_provider::score(
                candidate,
                Match {
                    video_name: name,
                    by_id,
                },
            );
            candidate_view(candidate, score)
        })
        .collect();
    views.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| right.download_count.cmp(&left.download_count))
            .then_with(|| left.provider_id.cmp(&right.provider_id))
    });
    Ok(Json(views))
}

/// Downloads one candidate of a manual search for an episode file and
/// records it, as for a movie file.
#[utoipa::path(
    post,
    path = "/api/v1/shows/{id}/files/{fid}/subtitles/download",
    tag = "subtitles",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("fid" = i32, Path, description = "Episode file id"),
    ),
    request_body = DownloadSubtitle,
    responses(
        (status = 201, description = "The downloaded subtitle", body = Subtitle),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or file", body = Problem),
        (status = 409, description = "The file already has this subtitle, or the subtitle provider is not configured", body = Problem),
        (status = 422, description = "Validation failed, or the candidate is not for this language and kind", body = Problem),
        (status = 429, description = "The subtitle download quota is used up until the reset time in the detail", body = Problem),
        (status = 502, description = "The subtitle provider failed", body = Problem),
    )
)]
pub async fn download_episode_subtitle(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, fid)): Path<(i32, i32)>,
    Json(body): Json<DownloadSubtitle>,
) -> Result<(StatusCode, Json<Subtitle>), Problem> {
    let show = load_show(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        show.root_folder_id,
    )
    .await?;
    let file = load_episode_file(&state, id, fid).await?;
    checked_language(&body.language)?;
    let Some(dir) = show_dir_for(&state, &show).await? else {
        return Err(failed("the show folder is not a valid path"));
    };
    if movie_file_path(&dir, &file.relative_path).is_none() {
        return Err(outside_show_folder());
    }
    let provider_id = body.provider_id.trim();
    if provider_id.is_empty() {
        return Err(Problem::validation("providerId", "must not be empty"));
    }
    let kind: Kind = body.kind.into();

    let candidates =
        search_episode_candidates(&state, &show, &file, Some(&body.language), Some(kind)).await?;
    let Some(candidate) = candidates.iter().find(|candidate| {
        candidate.id == provider_id
            && candidate.language.eq_ignore_ascii_case(&body.language)
            && candidate.kind == provider_kind(kind)
    }) else {
        return Err(Problem::validation(
            "providerId",
            "is not a candidate for this file, language and kind",
        ));
    };
    let candidate = candidate.clone();

    let _running = FETCH_LOCK.lock().await;
    if db::subtitles::find_for_episode_file(&state.db, file.id, &candidate.language, kind)
        .await
        .map_err(failed)?
        .is_some()
    {
        return Err(subtitle_exists());
    }
    let client = provider(&state)
        .await
        .map_err(|detail| subtitle_provider_not_configured(&detail))?;
    let downloaded = match client.download(&candidate.id).await {
        Ok(downloaded) => downloaded,
        Err(SubtitleError::QuotaExhausted { resets_at }) => {
            save_quota(
                &state,
                Some(Quota {
                    remaining: 0,
                    resets_at: Some(resets_at),
                }),
            )
            .await;
            return Err(subtitle_problem(SubtitleError::QuotaExhausted {
                resets_at,
            }));
        }
        Err(error @ SubtitleError::Unauthorized) => {
            save_quota(&state, client.quota()).await;
            return Err(subtitle_problem(error));
        }
        Err(error) => return Err(subtitle_problem(error)),
    };
    save_quota(&state, downloaded.quota).await;

    let score = subtitle_provider::score(
        &candidate,
        Match {
            video_name: episode_video_name(&file),
            by_id: show.tmdb_id.is_some() || show.imdb_id.is_some(),
        },
    );
    let relative = subtitle_relative_path(
        &file.relative_path,
        &candidate.language,
        kind,
        &downloaded.extension,
    );
    let Some(target) = movie_file_path(&dir, &relative) else {
        return Err(failed("the subtitle path is not a valid path"));
    };
    let bytes = downloaded.bytes;
    let written_path = target.clone();
    let written = tokio::task::spawn_blocking(move || write_subtitle(&target, &bytes))
        .await
        .map_err(failed)?
        .map_err(failed)?;
    if !written {
        return Err(subtitle_exists());
    }
    let recorded = db::subtitles::insert_provider(
        &state.db,
        db::subtitles::Downloaded {
            target: db::subtitles::Target::EpisodeFile(file.id),
            language: candidate.language.clone(),
            kind,
            relative_path: relative,
            provider: PROVIDER.to_owned(),
            provider_id: candidate.id.clone(),
            score,
        },
    )
    .await;
    match recorded {
        Ok(true) => {}
        Ok(false) => {
            if let Err(remove) = tokio::fs::remove_file(&written_path).await {
                tracing::warn!(%remove, "could not remove a subtitle that was not recorded");
            }
            return Err(subtitle_exists());
        }
        Err(error) => {
            if let Err(remove) = tokio::fs::remove_file(&written_path).await {
                tracing::warn!(%remove, "could not remove a subtitle that has no row");
            }
            return Err(failed(error));
        }
    }
    let row = db::subtitles::find_for_episode_file(&state.db, file.id, &candidate.language, kind)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the downloaded subtitle has no row"))?;
    let event = Event::new("subtitle.downloaded")
        .target("subtitle", row.id)
        .data(json!({
            "libraryId": library_id,
            "showId": id,
            "episodeFileId": file.id,
            "language": candidate.language,
            "kind": kind.as_str(),
            "providerId": candidate.id,
            "score": score,
        }));
    let actor = Actor::of(&state, &caller).await;
    record(&state, &actor, &ip, event).await;
    crate::events::emit(
        &state,
        "subtitle.downloaded",
        json!({
            "subtitleId": row.id,
            "libraryId": library_id,
            "showId": id,
            "episodeFileId": file.id,
            "language": candidate.language,
            "kind": kind.as_str(),
            "providerId": candidate.id,
            "score": score,
        }),
        &actor.event_actor(),
        Some(&format!("subtitle:{}", row.id)),
    )
    .await;
    Ok((StatusCode::CREATED, Json(Subtitle::from(row))))
}

/// Deletes a subtitle of an episode file: the file is discarded as a
/// deleted episode file is, and the row goes with it.
#[utoipa::path(
    delete,
    path = "/api/v1/shows/{id}/subtitles/{sid}",
    tag = "subtitles",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("sid" = i32, Path, description = "Subtitle id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or subtitle", body = Problem),
    )
)]
pub async fn delete_episode_subtitle(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, sid)): Path<(i32, i32)>,
) -> Result<StatusCode, Problem> {
    let show = load_show(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        show.root_folder_id,
    )
    .await?;
    let row = db::subtitles::find(&state.db, sid)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    // A subtitle of another show (or of a movie file) is not found here.
    let Some(episode_file_id) = row.episode_file_id else {
        return Err(Problem::not_found());
    };
    load_episode_file(&state, id, episode_file_id).await?;

    let root = db::root_folders::find(&state.db, show.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the show's root folder does not exist"))?;
    let Some(dir) = movie_dir(&root.path, &show.folder_name) else {
        return Err(failed("the show folder is not a valid path"));
    };
    let path = movie_file_path(&dir, &row.relative_path)
        .ok_or_else(|| failed(format!("unsafe subtitle path {:?}", row.relative_path)))?;
    crate::recycle_bin::ensure_root_for_source(&root.path, &path).await?;
    if tokio::fs::try_exists(&path).await.map_err(failed)? {
        crate::recycle_bin::discard_in_root(&state, &root.path, path, &row.relative_path).await?;
    }
    let data = json!({
        "showId": id,
        "language": row.language,
        "kind": row.kind,
        "relativePath": row.relative_path,
    });
    if !db::subtitles::delete(&state.db, sid)
        .await
        .map_err(failed)?
    {
        return Err(Problem::not_found());
    }
    let event = Event::new("subtitle.deleted")
        .target("subtitle", sid)
        .data(data);
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Preference when two files have the same language and kind: the common
/// text format first.
fn extension_rank(name: &str) -> usize {
    let extension = name.rsplit_once('.').map_or("", |(_, e)| e);
    subtitle::EXTENSIONS
        .iter()
        .position(|known| known.eq_ignore_ascii_case(extension))
        .unwrap_or(usize::MAX)
}

/// The subtitle files in the folder of `video`, found by name.
fn sidecars_of(dir: &std::path::Path, relative_video: &str) -> std::io::Result<Vec<Found>> {
    let (folder, video_name) = relative_video
        .rsplit_once(['/', '\\'])
        .map_or(("", relative_video), |(folder, name)| (folder, name));
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir.join(folder))? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            continue;
        }
        if crate::importer::is_temp_file_name(&name) {
            continue;
        }
        if let Some(sidecar) = subtitle::parse_sidecar(video_name, &name) {
            found.push(Found {
                language: sidecar.language,
                kind: sidecar.kind,
                relative_path: if folder.is_empty() {
                    name
                } else {
                    format!("{folder}/{name}")
                },
            });
        }
    }
    found.sort_by_key(|f| (extension_rank(&f.relative_path), f.relative_path.clone()));
    Ok(found)
}

/// The folder of a show, when it is on a valid path.
async fn show_dir_for(state: &AppState, show: &shows::Model) -> Result<Option<PathBuf>, Problem> {
    let root = db::root_folders::find(&state.db, show.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the show's root folder does not exist"))?;
    Ok(movie_dir(&root.path, &show.folder_name))
}

/// Records the subtitle files next to every episode file of `show`. Used by
/// adoption and by the scan route.
pub(crate) async fn scan_show(state: &AppState, show: &shows::Model) -> Result<(), Problem> {
    let Some(dir) = show_dir_for(state, show).await? else {
        return Ok(());
    };
    let files: Vec<episode_files::Model> = db::shows::files_of(&state.db, show.id)
        .await
        .map_err(failed)?;
    let found = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .filter(|file| movie_file_path(&dir, &file.relative_path).is_some())
            // A folder that cannot be read keeps what is recorded.
            .filter_map(|file| {
                sidecars_of(&dir, &file.relative_path)
                    .map_err(|error| {
                        tracing::warn!(%error, file = %file.relative_path, "subtitle scan");
                    })
                    .ok()
                    .map(|found| (file.id, found))
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(failed)?;
    for (file_id, found) in found {
        db::subtitles::sync_external(
            &state.db,
            db::subtitles::Target::EpisodeFile(file_id),
            &found,
        )
        .await
        .map_err(failed)?;
    }
    Ok(())
}

/// Records the subtitle files next to every video file of `movie`. Used by
/// adoption and by the scan route.
pub(crate) async fn scan_movie(state: &AppState, movie: &movies::Model) -> Result<(), Problem> {
    let root = root_path(state, movie).await?;
    let Some(dir) = movie_dir(&root, &movie.folder_name) else {
        return Ok(());
    };
    let files: Vec<movie_files::Model> = db::movies::files_of(&state.db, movie.id)
        .await
        .map_err(failed)?;
    let found = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .filter(|file| movie_file_path(&dir, &file.relative_path).is_some())
            // A folder that cannot be read keeps what is recorded.
            .filter_map(|file| {
                sidecars_of(&dir, &file.relative_path)
                    .map_err(|error| {
                        tracing::warn!(%error, file = %file.relative_path, "subtitle scan");
                    })
                    .ok()
                    .map(|found| (file.id, found))
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(failed)?;
    for (file_id, found) in found {
        db::subtitles::sync_external(&state.db, db::subtitles::Target::MovieFile(file_id), &found)
            .await
            .map_err(failed)?;
    }
    Ok(())
}

/// Settings keys (docs/10-configuration.md).
const MINIMUM_SCORE_KEY: &str = "subtitles.minimum_score";
const EXCLUDE_MACHINE_KEY: &str = "subtitles.exclude_machine_translated";
const API_KEY: &str = "subtitles.opensubtitles.api_key";
const USERNAME_KEY: &str = "subtitles.opensubtitles.username";
const PASSWORD_KEY: &str = "subtitles.opensubtitles.password";
/// The provider's last quota answer, written by Unseenarr.
const QUOTA_KEY: &str = "subtitles.opensubtitles.quota";
/// The name stored on a subtitle that a provider delivered.
const PROVIDER: &str = "opensubtitles";
/// The score a candidate needs by default.
pub const DEFAULT_MINIMUM_SCORE: i32 = 60;

fn provider_kind(kind: Kind) -> ProviderKind {
    match kind {
        Kind::Normal => ProviderKind::Normal,
        Kind::Hi => ProviderKind::HearingImpaired,
        Kind::Forced => ProviderKind::Forced,
    }
}

/// The secret from the environment, else the stored one.
async fn stored_secret(state: &AppState, key: &str) -> Result<Option<SecretSetting>, Problem> {
    if let Some(value) = state.settings_overrides.get(key) {
        return Ok(Some(SecretSetting::Set(value.clone())));
    }
    get_secret(&state.db, &state.secrets, key)
        .await
        .map_err(failed)
}

async fn provider_secret(state: &AppState, key: &str) -> Result<Option<Secret>, String> {
    match stored_secret(state, key).await {
        Ok(Some(SecretSetting::Set(secret))) => Ok(Some(secret)),
        Ok(_) => Ok(None),
        Err(_) => Err(format!("could not read {key}")),
    }
}

/// The default profile, from the environment when it sets it, else the
/// table. `None` when it is not set, does not parse, or names a profile
/// that is gone.
async fn default_profile_id(state: &AppState) -> Result<Option<i32>, Problem> {
    if let Some(raw) = state
        .settings_overrides
        .get(db::subtitles::DEFAULT_PROFILE_KEY)
    {
        let Some(id) = raw
            .expose()
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|id| i32::try_from(id).ok())
        else {
            return Ok(None);
        };
        return Ok(db::subtitles::find_profile(&state.db, id)
            .await
            .map_err(failed)?
            .map(|profile| profile.id));
    }
    db::subtitles::default_profile(&state.db)
        .await
        .map_err(failed)
}

/// The lowest score a candidate may have to be downloaded.
async fn minimum_score(state: &AppState) -> i32 {
    let stored = match state.settings_overrides.get(MINIMUM_SCORE_KEY) {
        Some(value) => value.expose().trim().parse::<i64>().ok(),
        None => get_i64(&state.db, MINIMUM_SCORE_KEY).await.ok().flatten(),
    };
    stored
        .and_then(|score| i32::try_from(score).ok())
        .unwrap_or(DEFAULT_MINIMUM_SCORE)
        .clamp(0, 100)
}

/// Whether machine and AI translated subtitles are left out.
async fn exclude_machine_translated(state: &AppState) -> bool {
    match state.settings_overrides.get(EXCLUDE_MACHINE_KEY) {
        Some(value) => value.expose().trim().parse::<bool>().ok(),
        None => get_bool(&state.db, EXCLUDE_MACHINE_KEY)
            .await
            .ok()
            .flatten(),
    }
    .unwrap_or(true)
}

/// The quota from the provider's last answer, so a restart does not call it
/// while the quota is used up.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredQuota {
    remaining: u32,
    resets_at: Option<DateTime<Utc>>,
}

async fn stored_quota(state: &AppState) -> Option<Quota> {
    let raw = get_string(&state.db, QUOTA_KEY).await.ok().flatten()?;
    let stored: StoredQuota = serde_json::from_str(&raw).ok()?;
    Some(Quota {
        remaining: stored.remaining,
        resets_at: stored.resets_at,
    })
}

async fn save_quota(state: &AppState, quota: Option<Quota>) {
    let Some(quota) = quota else {
        return;
    };
    let stored = StoredQuota {
        remaining: quota.remaining,
        resets_at: quota.resets_at,
    };
    match serde_json::to_string(&stored) {
        Ok(raw) => {
            if let Err(error) = db::settings::set_string(&state.db, QUOTA_KEY, &raw).await {
                tracing::warn!(%error, "could not store the subtitle quota");
            }
        }
        Err(error) => tracing::warn!(%error, "could not encode the subtitle quota"),
    }
}

/// The provider built from the stored settings. An environment override wins
/// over the table, as for TMDB.
pub(crate) async fn provider(state: &AppState) -> Result<OpenSubtitlesClient, String> {
    let Some(api_key) = provider_secret(state, API_KEY).await? else {
        return Err("the OpenSubtitles API key is not set".to_owned());
    };
    let Some(username) = provider_secret(state, USERNAME_KEY).await? else {
        return Err("the OpenSubtitles username is not set".to_owned());
    };
    let Some(password) = provider_secret(state, PASSWORD_KEY).await? else {
        return Err("the OpenSubtitles password is not set".to_owned());
    };
    Ok(OpenSubtitlesClient::new(
        state.http.clone(),
        &state.opensubtitles_base_url,
        api_key.expose(),
        username.expose(),
        password.expose(),
    )
    .with_min_delay(state.subtitles_min_delay)
    .with_quota(stored_quota(state).await))
}

/// 409: no subtitle provider is set up for this request yet, and the Owner
/// can fix it in the subtitle settings.
fn subtitle_provider_not_configured(detail: &str) -> Problem {
    let mut problem = Problem::new(
        StatusCode::CONFLICT,
        "subtitle_provider_not_configured",
        "The subtitle provider is not configured",
    );
    problem.detail = Some(detail.to_owned());
    problem
}

/// The problem for a failed provider call (docs/08-integrations.md): 502,
/// except an exhausted quota, which is 429 with the reset time in the detail.
fn subtitle_problem(error: SubtitleError) -> Problem {
    let (code, title) = match &error {
        SubtitleError::NotFound => (
            "subtitle_provider_not_found",
            "The subtitle provider does not know this subtitle",
        ),
        SubtitleError::Unauthorized => (
            "subtitle_provider_unauthorized",
            "The subtitle provider refused the API key or the login",
        ),
        SubtitleError::QuotaExhausted { .. } => (
            "subtitle_quota_exhausted",
            "The subtitle download quota is used up",
        ),
        SubtitleError::RateLimited => (
            "subtitle_provider_rate_limited",
            "The subtitle provider is rate limiting",
        ),
        SubtitleError::Unavailable(_) => (
            "subtitle_provider_unavailable",
            "The subtitle provider is not available",
        ),
    };
    let status = if matches!(error, SubtitleError::QuotaExhausted { .. }) {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::BAD_GATEWAY
    };
    tracing::warn!(%error, "subtitle provider");
    let mut problem = Problem::new(status, code, title);
    problem.detail = Some(error.to_string());
    problem
}

/// One fetch at a time. Two overlapping fetches would each start from the same
/// stored quota, spend it twice and write the same temporary file.
static FETCH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What one fetch did.
#[derive(Debug, Default)]
pub struct Fetch {
    pub downloaded: usize,
    pub failed: usize,
}

/// One wanted subtitle, normalized across movies and episodes so one
/// fetch loop serves both. The folder is resolved when the item is built,
/// so the loop never asks which kind of media it holds.
struct FetchOne {
    target: db::subtitles::Target,
    library_id: i32,
    movie_id: Option<i32>,
    show_id: Option<i32>,
    title: String,
    tmdb_id: Option<i32>,
    imdb_id: Option<String>,
    year: Option<i32>,
    season_number: Option<i32>,
    episode_number: Option<i32>,
    language: String,
    kind: Kind,
    /// The video path relative to its folder, and the folder itself.
    relative_path: String,
    dir: PathBuf,
}

async fn movie_fetch_items(
    state: &AppState,
    wanted: Vec<db::subtitles::Wanted>,
) -> Result<Vec<FetchOne>, String> {
    let mut items = Vec::new();
    for wanted in wanted {
        let Some(dir) = movie_dir_for(state, &wanted.movie).await? else {
            continue;
        };
        let library_id =
            db::libraries::library_of_root_folder(&state.db, wanted.movie.root_folder_id)
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "the movie's library does not exist".to_owned())?;
        items.push(FetchOne {
            target: db::subtitles::Target::MovieFile(wanted.file.id),
            library_id,
            movie_id: Some(wanted.movie.id),
            show_id: None,
            title: wanted.movie.title.clone(),
            tmdb_id: Some(wanted.movie.tmdb_id),
            imdb_id: wanted.movie.imdb_id.clone(),
            year: Some(wanted.movie.year),
            season_number: None,
            episode_number: None,
            language: wanted.language,
            kind: wanted.kind,
            relative_path: wanted.file.relative_path.clone(),
            dir,
        });
    }
    Ok(items)
}

async fn episode_fetch_items(
    state: &AppState,
    wanted: Vec<db::subtitles::WantedEpisode>,
) -> Result<Vec<FetchOne>, String> {
    let mut items = Vec::new();
    for wanted in wanted {
        let Some(dir) = show_dir_for(state, &wanted.show)
            .await
            .map_err(|error| error.title)?
        else {
            continue;
        };
        let library_id =
            db::libraries::library_of_root_folder(&state.db, wanted.show.root_folder_id)
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "the show's library does not exist".to_owned())?;
        items.push(FetchOne {
            target: db::subtitles::Target::EpisodeFile(wanted.file.id),
            library_id,
            movie_id: None,
            show_id: Some(wanted.show.id),
            title: wanted.show.title.clone(),
            tmdb_id: wanted.show.tmdb_id,
            imdb_id: wanted.show.imdb_id.clone(),
            year: Some(wanted.show.year),
            season_number: wanted.season_number,
            episode_number: wanted.episode_number,
            language: wanted.language,
            kind: wanted.kind,
            relative_path: wanted.file.relative_path.clone(),
            dir,
        });
    }
    Ok(items)
}

/// Searches and downloads the subtitles that one movie still wants. Used
/// after an import. Stops when the quota is used up or the provider refuses
/// the credentials.
pub async fn fetch_movie(state: &AppState, movie_id: i32) -> Result<Fetch, String> {
    let _running = FETCH_LOCK.lock().await;
    let wanted = db::subtitles::wanted(&state.db)
        .await
        .map_err(|error| format!("could not list wanted subtitles: {error}"))?
        .into_iter()
        .filter(|wanted| wanted.movie.id == movie_id)
        .collect();
    fetch(state, movie_fetch_items(state, wanted).await?).await
}

/// Searches and downloads the episode subtitles that one show still wants.
/// Used after a show import.
pub async fn fetch_show(state: &AppState, show_id: i32) -> Result<Fetch, String> {
    let _running = FETCH_LOCK.lock().await;
    let wanted = db::subtitles::wanted_episodes(&state.db)
        .await
        .map_err(|error| format!("could not list wanted subtitles: {error}"))?
        .into_iter()
        .filter(|wanted| wanted.show.id == show_id)
        .collect();
    fetch(state, episode_fetch_items(state, wanted).await?).await
}

/// Searches and downloads every wanted subtitle, of movies and episodes.
/// Used by the schedule. Stops when the quota is used up or the provider
/// refuses the credentials.
pub async fn fetch_wanted(state: &AppState) -> Result<Fetch, String> {
    let _running = FETCH_LOCK.lock().await;
    let movies = db::subtitles::wanted(&state.db)
        .await
        .map_err(|error| format!("could not list wanted subtitles: {error}"))?;
    let episodes = db::subtitles::wanted_episodes(&state.db)
        .await
        .map_err(|error| format!("could not list wanted subtitles: {error}"))?;
    let mut items = movie_fetch_items(state, movies).await?;
    items.extend(episode_fetch_items(state, episodes).await?);
    fetch(state, items).await
}

async fn fetch(state: &AppState, wanted: Vec<FetchOne>) -> Result<Fetch, String> {
    let mut summary = Fetch::default();
    if wanted.is_empty() {
        return Ok(summary);
    }
    let client = provider(state).await?;
    let minimum = minimum_score(state).await;
    let exclude = exclude_machine_translated(state).await;
    let mut hashes: HashMap<db::subtitles::Target, Option<String>> = HashMap::new();
    let mut first_error: Option<String> = None;
    for item in wanted {
        let Some(video) = movie_file_path(&item.dir, &item.relative_path) else {
            continue;
        };
        if !tokio::fs::try_exists(&video).await.unwrap_or(false) {
            tracing::warn!(
                file = item.target.file_id(),
                path = %item.relative_path,
                "skipping subtitles, the video file is missing"
            );
            continue;
        }
        let hash = match hashes.get(&item.target) {
            Some(hash) => hash.clone(),
            None => {
                let computed = tokio::task::spawn_blocking(move || hash_file(&video))
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())?;
                hashes.insert(item.target, computed.clone());
                computed
            }
        };
        let video_name = item
            .relative_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&item.relative_path)
            .to_owned();
        let query = SubtitleQuery {
            tmdb_id: item.tmdb_id,
            imdb_id: item.imdb_id.clone(),
            title: item.title.clone(),
            year: item.year,
            season_number: item.season_number,
            episode_number: item.episode_number,
            languages: vec![item.language.clone()],
            kinds: vec![provider_kind(item.kind)],
            hash,
            file_name: Some(video_name.clone()),
        };
        let candidates = match client.search(&query).await {
            Ok(candidates) => candidates,
            Err(SubtitleError::Unauthorized) => {
                save_quota(state, client.quota()).await;
                return Err("the subtitle provider refused the API key or the login".to_owned());
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    title = %item.title,
                    language = %item.language,
                    "subtitle search failed"
                );
                summary.failed += 1;
                first_error.get_or_insert_with(|| format!("{error}"));
                continue;
            }
        };
        let target = Match {
            video_name: &video_name,
            by_id: query.tmdb_id.is_some() || query.imdb_id.is_some(),
        };
        let Some((candidate, score)) = subtitle_provider::best(
            &candidates,
            &item.language,
            provider_kind(item.kind),
            target,
            minimum,
            exclude,
        ) else {
            continue;
        };
        let downloaded = match client.download(&candidate.id).await {
            Ok(downloaded) => downloaded,
            Err(SubtitleError::QuotaExhausted { resets_at }) => {
                save_quota(
                    state,
                    Some(Quota {
                        remaining: 0,
                        resets_at: Some(resets_at),
                    }),
                )
                .await;
                break;
            }
            Err(SubtitleError::Unauthorized) => {
                save_quota(state, client.quota()).await;
                return Err("the subtitle provider refused the API key or the login".to_owned());
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    title = %item.title,
                    language = %item.language,
                    "subtitle download failed"
                );
                summary.failed += 1;
                first_error.get_or_insert_with(|| format!("{error}"));
                continue;
            }
        };
        save_quota(state, downloaded.quota).await;
        let relative = subtitle_relative_path(
            &item.relative_path,
            &item.language,
            item.kind,
            &downloaded.extension,
        );
        let Some(target_path) = movie_file_path(&item.dir, &relative) else {
            summary.failed += 1;
            continue;
        };
        let bytes = downloaded.bytes;
        let written_path = target_path.clone();
        let written = tokio::task::spawn_blocking(move || write_subtitle(&target_path, &bytes))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        if !written {
            continue;
        }
        let recorded = db::subtitles::insert_provider(
            &state.db,
            db::subtitles::Downloaded {
                target: item.target,
                language: item.language.clone(),
                kind: item.kind,
                relative_path: relative,
                provider: PROVIDER.to_owned(),
                provider_id: candidate.id.clone(),
                score,
            },
        )
        .await;
        let recorded = match recorded {
            Ok(recorded) => recorded,
            Err(error) => {
                if let Err(remove) = tokio::fs::remove_file(&written_path).await {
                    tracing::warn!(%remove, "could not remove a subtitle that has no row");
                }
                return Err(format!("could not record the subtitle: {error}"));
            }
        };
        if recorded {
            summary.downloaded += 1;
            let row = match item.target {
                db::subtitles::Target::MovieFile(file_id) => {
                    db::subtitles::find_for_movie_file(
                        &state.db,
                        file_id,
                        &item.language,
                        item.kind,
                    )
                    .await
                }
                db::subtitles::Target::EpisodeFile(file_id) => {
                    db::subtitles::find_for_episode_file(
                        &state.db,
                        file_id,
                        &item.language,
                        item.kind,
                    )
                    .await
                }
            };
            if let Ok(Some(row)) = row {
                let payload = match item.target {
                    db::subtitles::Target::MovieFile(file_id) => json!({
                        "subtitleId": row.id,
                        "libraryId": item.library_id,
                        "movieId": item.movie_id,
                        "movieFileId": file_id,
                        "language": item.language,
                        "kind": item.kind.as_str(),
                        "providerId": candidate.id,
                        "score": score,
                    }),
                    db::subtitles::Target::EpisodeFile(file_id) => json!({
                        "subtitleId": row.id,
                        "libraryId": item.library_id,
                        "showId": item.show_id,
                        "episodeFileId": file_id,
                        "language": item.language,
                        "kind": item.kind.as_str(),
                        "providerId": candidate.id,
                        "score": score,
                    }),
                };
                crate::events::emit(
                    state,
                    "subtitle.downloaded",
                    payload,
                    crate::events::SYSTEM_ACTOR,
                    Some(&format!("subtitle:{}", row.id)),
                )
                .await;
            }
        }
    }
    if summary.failed > 0 {
        return Err(format!(
            "{} subtitle(s) failed: {}",
            summary.failed,
            first_error.unwrap_or_default()
        ));
    }
    Ok(summary)
}

/// The folder of a movie, when it is on a valid path.
async fn movie_dir_for(state: &AppState, movie: &movies::Model) -> Result<Option<PathBuf>, String> {
    let root = db::root_folders::find(&state.db, movie.root_folder_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "the movie's root folder does not exist".to_owned())?;
    Ok(movie_dir(&root.path, &movie.folder_name))
}

/// The name of a downloaded subtitle (docs/09-filesystem.md): the video's base
/// name, the language, the kind when it is not normal, and the extension.
fn subtitle_relative_path(video: &str, language: &str, kind: Kind, extension: &str) -> String {
    let (folder, name) = video
        .rsplit_once(['/', '\\'])
        .map_or(("", video), |(folder, name)| (folder, name));
    let base = name.rsplit_once('.').map_or(name, |(base, _)| base);
    let suffix = match kind {
        Kind::Normal => "",
        Kind::Hi => ".hi",
        Kind::Forced => ".forced",
    };
    let file = format!("{base}.{language}{suffix}.{extension}");
    if folder.is_empty() {
        file
    } else {
        format!("{folder}/{file}")
    }
}

/// Writes a subtitle through a temporary file and a rename, so a media server
/// never sees a half file. `false` when the target name exists: a subtitle is
/// never overwritten.
fn write_subtitle(target: &FsPath, bytes: &[u8]) -> std::io::Result<bool> {
    if target.exists() {
        return Ok(false);
    }
    crate::importer::write_temp_file(target, |temp| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn write_subtitle_uses_the_marker_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Movie.en.srt");
        let marker_temp = dir.path().join(".Movie.en.srt.unseenarr.tmp");
        let old_temp = dir.path().join(".Movie.en.srt.tmp");
        fs::write(&marker_temp, b"partial").unwrap();
        fs::write(&old_temp, b"other").unwrap();

        let written = write_subtitle(&target, b"subtitle").unwrap();

        assert!(written);
        assert_eq!(fs::read(&target).unwrap(), b"subtitle");
        assert!(!marker_temp.exists());
        assert_eq!(fs::read(&old_temp).unwrap(), b"other");
    }

    #[test]
    fn sidecar_paths_compare_case_by_platform() {
        let upper = FsPath::new("Movie.EN.srt");
        let lower = FsPath::new("Movie.en.srt");
        #[cfg(windows)]
        assert!(same_path(upper, lower));
        #[cfg(not(windows))]
        assert!(!same_path(upper, lower));
        assert!(same_path(
            FsPath::new("Season 1").join("Movie.en.srt").as_path(),
            FsPath::new("Season 1").join("Movie.en.srt").as_path()
        ));
    }
    #[test]
    fn subtitle_paths_split_windows_separators() {
        assert_eq!(
            subtitle_relative_path(
                r"Season 1\Example Show - S01E01.mkv",
                "en",
                Kind::Normal,
                "srt"
            ),
            "Season 1/Example Show - S01E01.en.srt"
        );
    }
}
