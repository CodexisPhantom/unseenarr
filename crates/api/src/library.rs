//! Adopting an existing library in place (docs/09-filesystem.md). Scan lists
//! the sub-folders of a root folder that no movie uses and proposes a TMDB
//! match for each; adopt stores the movies the user confirmed with their
//! existing folder names and files. The disk rescan reconciles the folders
//! of movies already in the library with the files on disk now. Nothing in
//! the library is moved, renamed or deleted; stale temporary files left by
//! interrupted writes are removed.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use db::movies::{Metadata, MovieError, NewFile, NewMovie as StoredNew};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinSet;
use unseenarr_core::backfill::{file_languages, file_quality};
use unseenarr_core::library::{
    FolderGuess, KnownEpisode, confident_match, confident_show_match, folder_season_number,
    guess_folder, is_extras_folder, is_movie_video, match_episode_file,
};
use unseenarr_core::metadata::{
    MetadataError, MetadataProvider, MovieSummary, ShowSummary, TvMetadataProvider,
};
use unseenarr_core::permission::Permission;
use unseenarr_core::quality::Quality;
use unseenarr_core::root_folder;
use unseenarr_core::tv_release;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, ImportRun, Require};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;
use crate::tmdb::{client, provider_error, tv_client, tv_provider_error};

/// Scheduled task that reconciles the movie folders with the database.
pub const DISK_SCAN_TASK: &str = "library.disk_scan";
/// Setting for the disk scan interval (`docs/10-configuration.md`).
pub const DISK_SCAN_INTERVAL_KEY: &str = "tasks.disk_scan_interval_hours";
/// Default disk scan interval, in hours.
pub const DEFAULT_DISK_SCAN_HOURS: u64 = 24;

/// TMDB calls in flight at once.
const PARALLEL: usize = 8;
/// How deep below the movie folder a video file is looked for.
const DEPTH: usize = 3;
const AVAILABILITIES: [&str; 3] = ["announced", "inCinemas", "released"];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "library");
    Problem::internal()
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScanRequest {
    root_folder_id: i32,
}

/// A video file of a folder.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScanFile {
    /// Relative to the movie folder.
    relative_path: String,
    size: i64,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ScanStatus {
    /// One confident TMDB match; ready to adopt.
    Matched,
    /// No confident match. Unseenarr does not guess.
    Unmatched,
    /// The match is a movie that the library has already, or that another
    /// folder of this scan matched first.
    Duplicate,
    /// The folder holds no movie video file.
    NoVideo,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScanFolder {
    folder_name: String,
    /// What the folder name says.
    title: String,
    year: Option<i32>,
    status: ScanStatus,
    /// The match, for `matched` and `duplicate`.
    tmdb_id: Option<i32>,
    match_title: Option<String>,
    match_year: Option<i32>,
    poster_path: Option<String>,
    /// Video files, the largest first. The largest is the main file.
    files: Vec<ScanFile>,
}

#[derive(Serialize, ToSchema)]
pub struct ScanResult {
    folders: Vec<ScanFolder>,
}

struct DiskFile {
    relative_path: String,
    size: u64,
}

/// The movie video files below `folder`, largest first. Skips extras
/// folders, samples and anything that is not a video. Symlinks are not
/// followed: a symlinked folder or file is left out (see `contained_dir`).
fn video_files(folder: &FsPath) -> std::io::Result<Vec<DiskFile>> {
    // The folder itself must be a real folder, not a link to one: a
    // symlink below the root could point anywhere.
    if std::fs::symlink_metadata(folder)?.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "folder is a symlink",
        ));
    }
    fn walk(
        dir: &FsPath,
        prefix: &str,
        depth: usize,
        out: &mut Vec<DiskFile>,
    ) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            // `file_type` does not follow links, so a symlinked folder is
            // not recursed into and a symlinked file is left out. Sizes
            // come from `symlink_metadata`, which does not follow either.
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            if crate::importer::is_temp_file_name(&name) {
                if file_type.is_file() {
                    crate::importer::remove_stale_temp_file(&entry.path());
                }
                continue;
            }
            if file_type.is_dir() {
                if depth < DEPTH && !is_extras_folder(&name) {
                    walk(&entry.path(), &relative, depth + 1, out)?;
                }
            } else if is_movie_video(&name)
                && let Ok(metadata) = std::fs::symlink_metadata(entry.path())
                && metadata.is_file()
            {
                out.push(DiskFile {
                    relative_path: relative,
                    size: metadata.len(),
                });
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(folder, "", 1, &mut files)?;
    files.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });
    Ok(files)
}

/// The names of the real sub-folders of `root`. Symlinked folders are
/// left out, and every folder's canonical path must stay under the
/// canonical root, so a link cannot pull a folder outside the root into
/// the scan. `symlink_metadata` does not follow the final component, so
/// a symlink to a folder is not a folder here.
fn list_dir_names(root: &FsPath, canonical_root: &FsPath) -> std::io::Result<Vec<String>> {
    Ok(std::fs::read_dir(root)?
        .filter_map(Result::ok)
        .filter(|entry| {
            let path = entry.path();
            std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir())
                && path
                    .canonicalize()
                    .is_ok_and(|c| c.starts_with(canonical_root) && c.as_path() != canonical_root)
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect())
}

/// Runs `job` for every input, at most [`PARALLEL`] at a time, and returns
/// the results in input order.
async fn in_parallel<I, T, F, Fut>(inputs: Vec<I>, job: F) -> Vec<T>
where
    I: Send + 'static,
    T: Send + 'static,
    F: Fn(I) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
{
    let total = inputs.len();
    let mut results: Vec<Option<T>> = (0..total).map(|_| None).collect();
    let mut running = JoinSet::new();
    let mut collect = |done: Result<(usize, T), tokio::task::JoinError>| {
        if let Ok((index, value)) = done {
            results[index] = Some(value);
        }
    };
    for (index, input) in inputs.into_iter().enumerate() {
        if running.len() >= PARALLEL
            && let Some(done) = running.join_next().await
        {
            collect(done);
        }
        let future = job(input);
        running.spawn(async move { (index, future.await) });
    }
    while let Some(done) = running.join_next().await {
        collect(done);
    }
    results.into_iter().flatten().collect()
}

/// The TMDB movie for a folder: the id tag, else the IMDb tag, else a
/// confident text match.
async fn resolve(
    tmdb: &dyn MetadataProvider,
    guess: &FolderGuess,
) -> Result<Option<MovieSummary>, MetadataError> {
    if let Some(id) = guess.tmdb_id {
        match tmdb.details(id).await {
            Ok(details) => return Ok(Some(details.summary)),
            Err(MetadataError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    if let Some(imdb) = &guess.imdb_id {
        let mut found = tmdb.find_by_imdb_id(imdb).await?;
        if found.len() == 1 {
            return Ok(found.pop());
        }
    }
    if guess.title.is_empty() {
        return Ok(None);
    }
    let results = tmdb.search(&guess.title).await?;
    Ok(confident_match(guess, &results).cloned())
}

async fn root_folder(
    state: &AppState,
    caller: &Caller,
    id: i32,
    media_kind: &str,
) -> Result<db::entities::root_folders::Model, Problem> {
    let root = db::root_folders::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(|| Problem::validation("rootFolderId", "must be the id of a root folder"))?;
    if !caller.allows_in_library(Permission::ImportRun, root.library_id) {
        return Err(Problem::not_found());
    }
    crate::root_folders::check_kind(&root, media_kind, "rootFolderId")?;
    Ok(root)
}

async fn root_path(
    state: &AppState,
    caller: &Caller,
    id: i32,
    media_kind: &str,
) -> Result<PathBuf, Problem> {
    Ok(PathBuf::from(
        root_folder(state, caller, id, media_kind).await?.path,
    ))
}

/// Lists the folders of a root folder that no movie uses, with a proposed
/// TMDB match and the video files of each. Changes no library record and
/// removes stale temporary files, so it can run again and again: adopted
/// folders no longer appear.
#[utoipa::path(
    post,
    path = "/api/v1/library/scan",
    tag = "library",
    request_body = ScanRequest,
    responses(
        (status = 200, description = "The folders no movie uses", body = ScanResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The TMDB key is not set (`tmdb_not_configured`)", body = Problem),
        (status = 422, description = "No such root folder, or it cannot be read", body = Problem),
        (status = 502, description = "TMDB failed or refused the key", body = Problem),
    )
)]
pub async fn scan(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    Json(body): Json<ScanRequest>,
) -> Result<Json<ScanResult>, Problem> {
    let root = root_path(&state, &caller, body.root_folder_id, db::profiles::MOVIE).await?;
    let known = db::root_folders::movie_folder_names(&state.db, body.root_folder_id)
        .await
        .map_err(failed)?;
    let mut taken: HashSet<i32> = db::movies::tmdb_ids(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .collect();
    let tmdb: Arc<dyn MetadataProvider> = Arc::from(client(&state).await?);

    let found = tokio::task::spawn_blocking(move || {
        let canonical_root = root.canonicalize()?;
        let names = list_dir_names(&root, &canonical_root)?;
        let folders: Vec<_> = root_folder::unmapped(names, &known)
            .into_iter()
            .map(|name| {
                let files = video_files(&root.join(&name)).unwrap_or_else(|error| {
                    tracing::warn!(%error, folder = %name, "library scan");
                    Vec::new()
                });
                (name, files)
            })
            .collect();
        std::io::Result::Ok(folders)
    })
    .await
    .map_err(failed)?
    .map_err(|_| Problem::validation("rootFolderId", "cannot be read"))?;

    // Folders without a video need no TMDB call.
    let lookups: Vec<_> = found
        .iter()
        .map(|(name, files)| (!files.is_empty()).then(|| guess_folder(name)))
        .collect();
    let provider = tmdb.clone();
    let resolved = in_parallel(lookups.clone(), move |guess| {
        let provider = provider.clone();
        async move {
            match guess {
                Some(guess) => resolve(&*provider, &guess).await,
                None => Ok(None),
            }
        }
    })
    .await;

    let mut folders = Vec::with_capacity(found.len());
    for (((name, files), guess), resolved) in found.into_iter().zip(lookups).zip(resolved) {
        let guess = guess.unwrap_or_else(|| guess_folder(&name));
        let matched = resolved.map_err(provider_error)?;
        let status = match (&matched, files.is_empty()) {
            (_, true) => ScanStatus::NoVideo,
            (None, _) => ScanStatus::Unmatched,
            (Some(movie), _) if !taken.insert(movie.tmdb_id) => ScanStatus::Duplicate,
            _ => ScanStatus::Matched,
        };
        folders.push(ScanFolder {
            folder_name: name,
            title: guess.title,
            year: guess.year,
            status,
            tmdb_id: matched.as_ref().map(|m| m.tmdb_id),
            match_title: matched.as_ref().map(|m| m.title.clone()),
            match_year: matched.as_ref().and_then(MovieSummary::year),
            poster_path: matched.and_then(|m| m.poster_path),
            files: files
                .into_iter()
                .map(|file| ScanFile {
                    relative_path: file.relative_path,
                    size: i64::try_from(file.size).unwrap_or(i64::MAX),
                })
                .collect(),
        });
    }
    Ok(Json(ScanResult { folders }))
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdoptItem {
    /// A sub-folder of the root folder.
    folder_name: String,
    tmdb_id: i32,
}

fn default_true() -> bool {
    true
}

fn default_availability() -> String {
    "released".to_owned()
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdoptRequest {
    root_folder_id: i32,
    /// The first is the primary profile; it gets the largest file.
    quality_profile_ids: Vec<i32>,
    #[serde(default = "default_true")]
    monitored: bool,
    /// `announced`, `inCinemas` or `released`.
    #[serde(default = "default_availability")]
    minimum_availability: String,
    #[serde(default)]
    tags: Vec<i32>,
    movies: Vec<AdoptItem>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Adopted {
    folder_name: String,
    movie_id: i32,
    /// Video files stored: the main file and the unmanaged ones.
    file_count: usize,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdoptFailure {
    folder_name: String,
    /// `folder_not_found`, `no_video_file`, `movie_exists`, `folder_taken`,
    /// `tmdb_not_found`, `no_release_date` or `tmdb_unavailable`.
    code: String,
    message: String,
}

#[derive(Serialize, ToSchema)]
pub struct AdoptResult {
    adopted: Vec<Adopted>,
    /// Folders that were not adopted. The others are adopted anyway.
    failed: Vec<AdoptFailure>,
}

fn failure(folder_name: &str, code: &str, message: &str) -> AdoptFailure {
    AdoptFailure {
        folder_name: folder_name.to_owned(),
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

/// A folder name that is one plain component, so it cannot leave the root.
fn plain_folder(name: &str) -> bool {
    let mut parts = FsPath::new(name).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

/// The sub-folder `name` of `root` when it is a real folder under the
/// canonical root; `None` when it is missing, a symlink, or resolves
/// outside the root. Adoption re-checks the client-supplied name with
/// this instead of trusting the scan (or the client).
fn contained_dir(root: &FsPath, canonical_root: &FsPath, name: &str) -> Option<PathBuf> {
    if !plain_folder(name) {
        return None;
    }
    let folder = root.join(name);
    if !std::fs::symlink_metadata(&folder).is_ok_and(|m| m.file_type().is_dir()) {
        return None;
    }
    let canonical = folder.canonicalize().ok()?;
    (canonical.starts_with(canonical_root) && canonical.as_path() != canonical_root)
        .then_some(folder)
}

/// Adopts the confirmed folders: each becomes a movie that keeps its folder
/// name and file names. The largest video file belongs to the primary
/// profile; other video files are stored as unmanaged files. The quality of
/// each file is read from its file name, then from the folder name, and is
/// `Unknown` when neither says. A folder that cannot be adopted is reported
/// and the others still are.
#[utoipa::path(
    post,
    path = "/api/v1/library/adopt",
    tag = "library",
    request_body = AdoptRequest,
    responses(
        (status = 200, description = "What was adopted and what was not", body = AdoptResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The TMDB key is not set (`tmdb_not_configured`)", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn adopt(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<AdoptRequest>,
) -> Result<Json<AdoptResult>, Problem> {
    if body.quality_profile_ids.is_empty() {
        return Err(Problem::validation(
            "qualityProfileIds",
            "must hold at least one quality profile",
        ));
    }
    if !AVAILABILITIES.contains(&body.minimum_availability.as_str()) {
        return Err(Problem::validation(
            "minimumAvailability",
            "must be `announced`, `inCinemas` or `released`",
        ));
    }
    let root_row = root_folder(&state, &caller, body.root_folder_id, db::profiles::MOVIE).await?;
    let library_id = root_row.library_id;
    let root = PathBuf::from(root_row.path);
    for id in &body.quality_profile_ids {
        crate::movies::check_profile(&state, *id, "qualityProfileIds").await?;
    }
    crate::movies::check_tags(&state, &body.tags).await?;
    let tmdb: Arc<dyn MetadataProvider> = Arc::from(client(&state).await?);

    // Read the disk again: the client's view may be old, and its folder
    // names are untrusted.
    let mut failed_items = Vec::new();
    let mut items = Vec::new();
    for item in body.movies {
        if !plain_folder(&item.folder_name) {
            failed_items.push(failure(
                &item.folder_name,
                "folder_not_found",
                "The folder is not a sub-folder of the root folder",
            ));
        } else {
            items.push(item);
        }
    }
    let disk_root = root.clone();
    let on_disk = tokio::task::spawn_blocking(move || {
        let canonical_root = disk_root.canonicalize().ok();
        items
            .into_iter()
            .map(|item| {
                let files = canonical_root
                    .as_deref()
                    .and_then(|cr| contained_dir(&disk_root, cr, &item.folder_name))
                    .map(|folder| video_files(&folder).unwrap_or_default());
                (item, files)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(failed)?;

    let mut ready = Vec::new();
    for (item, files) in on_disk {
        match files {
            None => failed_items.push(failure(
                &item.folder_name,
                "folder_not_found",
                "The folder does not exist in the root folder",
            )),
            Some(files) if files.is_empty() => failed_items.push(failure(
                &item.folder_name,
                "no_video_file",
                "The folder holds no movie video file",
            )),
            Some(files) => ready.push((item, files)),
        }
    }

    let provider = tmdb.clone();
    let details = in_parallel(
        ready.iter().map(|(item, _)| item.tmdb_id).collect(),
        move |id: i32| {
            let provider = provider.clone();
            async move { provider.details(id).await }
        },
    )
    .await;

    let actor = Actor::of(&state, &caller).await;
    let mut adopted = Vec::new();
    for ((item, files), details) in ready.into_iter().zip(details) {
        let (metadata, collection) = match details {
            Ok(details) => match Metadata::from_details(&details) {
                Some(metadata) => (metadata, details.collection),
                None => {
                    failed_items.push(failure(
                        &item.folder_name,
                        "no_release_date",
                        "The movie has no release date on TMDB yet, so no year",
                    ));
                    continue;
                }
            },
            Err(MetadataError::NotFound) => {
                failed_items.push(failure(
                    &item.folder_name,
                    "tmdb_not_found",
                    "The TMDB id is not a movie",
                ));
                continue;
            }
            Err(error) => {
                tracing::warn!(%error, "library adopt");
                failed_items.push(failure(
                    &item.folder_name,
                    "tmdb_unavailable",
                    "TMDB failed or refused the key",
                ));
                continue;
            }
        };
        let collection_id = match &collection {
            Some(reference) => Some(
                db::collections::ensure(&state.db, tmdb.as_ref(), reference)
                    .await
                    .map_err(failed)?,
            ),
            None => None,
        };
        let stored: Vec<NewFile> = files
            .iter()
            .map(|file| NewFile {
                relative_path: file.relative_path.clone(),
                size: i64::try_from(file.size).unwrap_or(i64::MAX),
                quality_id: file_quality(&file.relative_path, &item.folder_name).id(),
                languages: file_languages(&file.relative_path, &item.folder_name),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            })
            .collect();
        let created = {
            let _folder_guard = state
                .grabs
                .acquire_folder(body.root_folder_id, &item.folder_name)
                .await;
            db::movies::create_with_files(
                &state.db,
                StoredNew {
                    metadata,
                    root_folder_id: body.root_folder_id,
                    folder_name: item.folder_name.clone(),
                    monitored: body.monitored,
                    minimum_availability: body.minimum_availability.clone(),
                    collection_id,
                },
                &body.quality_profile_ids,
                &body.tags,
                &stored,
            )
            .await
        };
        match created {
            Ok(movie) => {
                let event = Event::new("movie.adopted")
                    .target("movie", movie.model.id)
                    .data(json!({
                        "title": movie.model.title,
                        "tmdbId": movie.model.tmdb_id,
                        "folderName": item.folder_name,
                    }));
                record(&state, &actor, &ip, event).await;
                crate::events::emit(
                    &state,
                    "movie.added",
                    json!({
                        "movieId": movie.model.id,
                        "tmdbId": movie.model.tmdb_id,
                        "title": movie.model.title,
                        "year": movie.model.year,
                        "rootFolderId": body.root_folder_id,
                        "libraryId": library_id,
                    }),
                    &actor.event_actor(),
                    Some(&format!("movie:{}", movie.model.id)),
                )
                .await;
                // Subtitle files next to the videos are recorded too. A
                // failure is logged; the movie is adopted either way.
                let _ = crate::subtitles::scan_movie(&state, &movie.model).await;
                adopted.push(Adopted {
                    folder_name: item.folder_name,
                    movie_id: movie.model.id,
                    file_count: stored.len(),
                });
            }
            Err(MovieError::TmdbTaken) => failed_items.push(failure(
                &item.folder_name,
                "movie_exists",
                "The movie is already in the library",
            )),
            Err(MovieError::FolderTaken) => failed_items.push(failure(
                &item.folder_name,
                "folder_taken",
                "Another movie or show in this root folder has the same or a nested folder name",
            )),
            Err(MovieError::Excluded) => failed_items.push(failure(
                &item.folder_name,
                "movie_excluded",
                "The movie is on the import exclusion list",
            )),
            Err(error) => return Err(failed(format!("{error:?}"))),
        }
    }
    Ok(Json(AdoptResult {
        adopted,
        failed: failed_items,
    }))
}

/// One episode a scanned show file covers.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowScanEpisode {
    season_number: i32,
    episode_number: i32,
}

/// A video file of a show folder, with the episodes its name covers.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowScanFile {
    /// Relative to the show folder.
    relative_path: String,
    size: i64,
    /// The episodes the file covers; empty when none matches, in which
    /// case adoption lists the file as unmatched and does not store it.
    episodes: Vec<ShowScanEpisode>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ShowScanStatus {
    /// One confident provider match; ready to adopt.
    Matched,
    /// No confident match. Unseenarr does not guess.
    Unmatched,
    /// The match is a show that the library has already, or that another
    /// folder of this scan matched first.
    Duplicate,
    /// The folder holds no show video file.
    NoVideo,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowScanFolder {
    folder_name: String,
    /// What the folder name says.
    title: String,
    year: Option<i32>,
    status: ShowScanStatus,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    match_title: Option<String>,
    match_year: Option<i32>,
    poster_path: Option<String>,
    /// True when a video file sits in a `Season N` or `Specials` folder.
    season_folder: bool,
    /// Video files, the largest first, each with its episodes.
    files: Vec<ShowScanFile>,
}

#[derive(Serialize, ToSchema)]
pub struct ShowScanResult {
    folders: Vec<ShowScanFolder>,
}

fn known_episodes(metadata: &db::shows::Metadata) -> Vec<KnownEpisode> {
    metadata
        .seasons
        .iter()
        .flat_map(|season| {
            season.episodes.iter().map(|episode| KnownEpisode {
                season_number: season.season_number,
                episode_number: episode.episode_number,
                absolute_number: None,
                air_date: episode.air_date.clone(),
            })
        })
        .collect()
}

/// The name of the folder directly holding `relative_path`, if any.
fn parent_folder(relative_path: &str) -> Option<&str> {
    relative_path
        .rsplit_once('/')
        .map(|(parent, _)| parent.rsplit('/').next().unwrap_or(parent))
}

fn file_season(relative_path: &str) -> Option<i32> {
    parent_folder(relative_path).and_then(folder_season_number)
}

fn in_season_folder(relative_path: &str) -> bool {
    relative_path
        .split('/')
        .next()
        .and_then(folder_season_number)
        .is_some()
}

fn scanned_files(
    files: &[DiskFile],
    episodes: &[KnownEpisode],
    show_title: Option<&str>,
) -> Vec<ShowScanFile> {
    files
        .iter()
        .map(|file| {
            let name = file
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&file.relative_path);
            let parsed = tv_release::parse(name);
            let folder_season = file_season(&file.relative_path);
            ShowScanFile {
                relative_path: file.relative_path.clone(),
                size: i64::try_from(file.size).unwrap_or(i64::MAX),
                episodes: match_episode_file(name, &parsed, episodes, folder_season, show_title)
                    .into_iter()
                    .map(|(season_number, episode_number)| ShowScanEpisode {
                        season_number,
                        episode_number,
                    })
                    .collect(),
            }
        })
        .collect()
}

/// How a show is keyed for duplicate detection: its TMDB id when it has
/// one, else its TVDB id.
fn show_identity(tmdb_id: Option<i32>, tvdb_id: Option<i32>) -> Option<String> {
    match (tmdb_id.filter(|id| *id > 0), tvdb_id) {
        (Some(id), _) => Some(format!("t{id}")),
        (None, Some(id)) => Some(format!("v{id}")),
        (None, None) => None,
    }
}

/// The show for a folder: the TVDB tag, else the TMDB tag, else the IMDb
/// tag, else a confident text match through the providers in their
/// configured order.
async fn resolve_show(
    provider: &dyn TvMetadataProvider,
    guess: &FolderGuess,
) -> Result<Option<ShowSummary>, MetadataError> {
    if let Some(id) = guess.tvdb_id {
        let mut found = provider.find_shows_by_tvdb_id(id).await?;
        if found.len() == 1 {
            return Ok(found.pop());
        }
    }
    if let Some(id) = guess.tmdb_id {
        match provider.show_details(id).await {
            Ok(details) => return Ok(Some(details.summary)),
            Err(MetadataError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    if let Some(imdb) = &guess.imdb_id {
        let mut found = provider.find_shows_by_imdb_id(imdb).await?;
        if found.len() == 1 {
            return Ok(found.pop());
        }
    }
    if guess.title.is_empty() {
        return Ok(None);
    }
    let results = provider.search_shows(&guess.title).await?;
    Ok(confident_show_match(guess, &results).cloned())
}

/// The full show metadata for one of the two ids; the TMDB path is used
/// when both are given, as in `POST /shows`.
async fn show_metadata(
    provider: &dyn TvMetadataProvider,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
) -> Result<db::shows::Metadata, db::shows::ShowError> {
    match tmdb_id.filter(|id| *id > 0) {
        Some(id) => db::shows::Metadata::fetch(provider, id).await,
        None => {
            db::shows::Metadata::fetch_by_tvdb_id(
                provider,
                tvdb_id.expect("one show id was checked by the caller"),
            )
            .await
        }
    }
}

/// Lists the folders of a root folder that no show uses, with a proposed
/// provider match for each and, for a match, the episodes every video
/// file covers. Adoption never moves, renames or deletes library files, so
/// those files stay byte-identical (docs/09-filesystem.md, "Adopting a
/// Sonarr library"); stale temporary files are removed.
#[utoipa::path(
    post,
    path = "/api/v1/library/shows/scan",
    tag = "library",
    request_body = ScanRequest,
    responses(
        (status = 200, description = "The folders no show uses", body = ShowScanResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "No metadata provider key is set (`provider_not_configured`)", body = Problem),
        (status = 422, description = "No such root folder, or it cannot be read", body = Problem),
        (status = 502, description = "Every configured metadata provider failed", body = Problem),
    )
)]
pub async fn scan_shows(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    Json(body): Json<ScanRequest>,
) -> Result<Json<ShowScanResult>, Problem> {
    let root = root_path(&state, &caller, body.root_folder_id, db::profiles::SHOW).await?;
    let known = db::root_folders::show_folder_names(&state.db, body.root_folder_id)
        .await
        .map_err(failed)?;
    let mut taken: HashSet<String> = db::shows::list(&state.db)
        .await
        .map_err(failed)?
        .iter()
        .filter_map(|show| show_identity(show.tmdb_id, show.tvdb_id))
        .collect();
    let provider: Arc<dyn TvMetadataProvider> = Arc::from(tv_client(&state).await?);

    let found = tokio::task::spawn_blocking(move || {
        let canonical_root = root.canonicalize()?;
        let names = list_dir_names(&root, &canonical_root)?;
        let folders: Vec<_> = root_folder::unmapped(names, &known)
            .into_iter()
            .map(|name| {
                let files = video_files(&root.join(&name)).unwrap_or_else(|error| {
                    tracing::warn!(%error, folder = %name, "show library scan");
                    Vec::new()
                });
                (name, files)
            })
            .collect();
        std::io::Result::Ok(folders)
    })
    .await
    .map_err(failed)?
    .map_err(|_| Problem::validation("rootFolderId", "cannot be read"))?;

    // Folders without a video need no provider call.
    let lookups: Vec<_> = found
        .iter()
        .map(|(name, files)| (!files.is_empty()).then(|| guess_folder(name)))
        .collect();
    let resolving = provider.clone();
    let resolved = in_parallel(lookups.clone(), move |guess| {
        let resolving = resolving.clone();
        async move {
            match guess {
                Some(guess) => resolve_show(&*resolving, &guess).await,
                None => Ok(None),
            }
        }
    })
    .await;

    // The episodes of a matched show, so each file can be mapped in the
    // review. A show without a first air date cannot be adopted, so it
    // is listed unmatched and needs no fetch.
    let fetches: Vec<_> = resolved
        .iter()
        .zip(found.iter())
        .map(|(summary, (_, files))| match summary {
            Ok(Some(show)) if !files.is_empty() && show.year().is_some() => {
                Some((show.tmdb_id, show.tvdb_id))
            }
            _ => None,
        })
        .collect();
    let fetching = provider.clone();
    let fetched = in_parallel(fetches, move |ids| {
        let fetching = fetching.clone();
        async move {
            match ids {
                Some((tmdb_id, tvdb_id)) => {
                    Some(show_metadata(&*fetching, Some(tmdb_id), tvdb_id).await)
                }
                None => None,
            }
        }
    })
    .await;

    let mut folders = Vec::with_capacity(found.len());
    for (((name, files), guess), (resolved, fetched)) in found
        .into_iter()
        .zip(lookups)
        .zip(resolved.into_iter().zip(fetched))
    {
        let guess = guess.unwrap_or_else(|| guess_folder(&name));
        let matched = resolved.map_err(tv_provider_error)?;
        let mut tmdb_id = matched
            .as_ref()
            .map(|show| show.tmdb_id)
            .filter(|id| *id > 0);
        let mut tvdb_id = matched.as_ref().and_then(|show| show.tvdb_id);
        let season_folder = files
            .iter()
            .any(|file| in_season_folder(&file.relative_path));
        let known: Vec<KnownEpisode> = match (fetched, &matched) {
            (Some(Ok(metadata)), Some(_)) => {
                // The details know ids a search result cannot carry.
                if metadata.tmdb_id > 0 {
                    tmdb_id = Some(metadata.tmdb_id);
                }
                tvdb_id = metadata.tvdb_id.or(tvdb_id);
                known_episodes(&metadata)
            }
            (Some(Err(db::shows::ShowError::Provider(error))), _) => {
                return Err(tv_provider_error(error));
            }
            (Some(Err(error)), _) => return Err(failed(format!("{error:?}"))),
            _ => Vec::new(),
        };
        let duplicate = show_identity(tmdb_id, tvdb_id).is_some_and(|key| !taken.insert(key));
        let status = match (&matched, files.is_empty()) {
            (_, true) => ShowScanStatus::NoVideo,
            (None, _) => ShowScanStatus::Unmatched,
            (_, _) if duplicate || matched.as_ref().is_some_and(|show| show.year().is_none()) => {
                if duplicate {
                    ShowScanStatus::Duplicate
                } else {
                    ShowScanStatus::Unmatched
                }
            }
            _ => ShowScanStatus::Matched,
        };
        let mapped = matches!(status, ShowScanStatus::Matched);
        let show_title = matched.as_ref().map(|show| show.title.clone());
        folders.push(ShowScanFolder {
            folder_name: name,
            title: guess.title,
            year: guess.year,
            status,
            tmdb_id,
            tvdb_id,
            match_title: show_title.clone(),
            match_year: matched.as_ref().and_then(ShowSummary::year),
            poster_path: matched.and_then(|show| show.poster_path),
            season_folder,
            files: scanned_files(
                &files,
                if mapped { &known } else { &[] },
                show_title.as_deref(),
            ),
        });
    }
    Ok(Json(ShowScanResult { folders }))
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowAdoptItem {
    /// A sub-folder of the root folder.
    folder_name: String,
    /// TMDB id of the show; used when both ids are given.
    #[serde(default)]
    tmdb_id: Option<i32>,
    /// TVDB id of the show, for scanners that know no TMDB id.
    #[serde(default)]
    tvdb_id: Option<i32>,
}

fn default_all() -> String {
    "all".to_owned()
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowAdoptRequest {
    root_folder_id: i32,
    /// Show quality profile ids; the first is the primary profile. Omitted
    /// attaches the default show profile (`Any`). An explicit empty list is
    /// invalid.
    #[serde(default)]
    quality_profile_ids: Option<Vec<i32>>,
    #[serde(default = "default_true")]
    monitored: bool,
    /// `all` or `none`: how episodes that air later are monitored.
    #[serde(default = "default_all")]
    monitor_new_items: String,
    /// `all`, `future`, `missing` or `none`, as on the show add form.
    /// `missing` does not monitor episodes that have a file.
    #[serde(default = "default_all")]
    monitor_option: String,
    shows: Vec<ShowAdoptItem>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdoptedShow {
    folder_name: String,
    show_id: i32,
    /// Files matched to episodes and stored.
    file_count: usize,
    /// Video files that matched no episode; listed, not stored.
    unmatched_file_count: usize,
}

#[derive(Serialize, ToSchema)]
pub struct ShowAdoptResult {
    adopted: Vec<AdoptedShow>,
    /// Folders that were not adopted. The others are adopted anyway.
    failed: Vec<AdoptFailure>,
}

/// The failure code and message for a show that cannot be fetched or
/// created, in the shape the review page shows.
fn show_failure(folder_name: &str, error: &db::shows::ShowError) -> AdoptFailure {
    use db::shows::ShowError;
    let (code, message) = match error {
        ShowError::TmdbTaken | ShowError::TvdbTaken => {
            ("show_exists", "The show is already in the library")
        }
        ShowError::Excluded => ("show_excluded", "The show is on the import exclusion list"),
        ShowError::FolderTaken => (
            "folder_taken",
            "Another show or movie in this root folder has the same or a nested folder name",
        ),
        ShowError::NoYear => ("no_year", "The show has no first air date yet, so no year"),
        ShowError::Provider(MetadataError::NotFound) => {
            ("provider_not_found", "The show is not on TMDB or TVDB")
        }
        ShowError::Provider(_) => ("provider_unavailable", "A metadata provider failed"),
        ShowError::NotFound | ShowError::NoNumberingId => {
            ("provider_not_found", "The show is not on TMDB or TVDB")
        }
        ShowError::Db(_)
        | ShowError::UnknownReference
        | ShowError::ProfileTaken
        | ShowError::PrimaryProfile
        | ShowError::LastProfile
        | ShowError::AliasTaken
        | ShowError::InvalidAlias
        | ShowError::ActiveDownloads(_) => ("provider_unavailable", "A metadata provider failed"),
    };
    failure(folder_name, code, message)
}

/// Adopts the confirmed show folders: each becomes a show that keeps its
/// folder name, its `Season N` layout and its file names, with the requested
/// show profiles attached (the first is primary), or the default show
/// profile when `qualityProfileIds` is omitted. Every video file matched
/// to episodes is stored with its links; a file that matches none is
/// counted as unmatched and not stored. Nothing in the library is moved,
/// renamed or deleted, so library files stay byte-identical; stale
/// temporary files are removed. A folder that cannot be adopted is
/// reported and the others still are.
#[utoipa::path(
    post,
    path = "/api/v1/library/shows/adopt",
    tag = "library",
    request_body = ShowAdoptRequest,
    responses(
        (status = 200, description = "What was adopted and what was not", body = ShowAdoptResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "No metadata provider key is set (`provider_not_configured`)", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn adopt_shows(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<ShowAdoptRequest>,
) -> Result<Json<ShowAdoptResult>, Problem> {
    let root = root_folder(&state, &caller, body.root_folder_id, db::profiles::SHOW).await?;
    crate::shows::check_monitor_option(&body.monitor_option)?;
    crate::shows::check_monitor_new_items(&body.monitor_new_items)?;
    let quality_profile_ids = match &body.quality_profile_ids {
        Some(ids) if ids.is_empty() => {
            return Err(Problem::validation(
                "qualityProfileIds",
                "must hold at least one quality profile",
            ));
        }
        Some(ids) => {
            for id in ids {
                crate::movies::check_profile_for_kind(
                    &state,
                    *id,
                    "qualityProfileIds",
                    db::profiles::SHOW,
                )
                .await?;
            }
            ids.clone()
        }
        None => Vec::new(),
    };
    let library_id = root.library_id;
    let root = PathBuf::from(root.path);
    let provider: Arc<dyn TvMetadataProvider> = Arc::from(tv_client(&state).await?);
    let mut taken_folders: HashSet<String> =
        db::root_folders::show_folder_names(&state.db, body.root_folder_id)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|name| root_folder::folder_key(&name))
            .collect();

    // Read the disk again: the client's view may be old, and its folder
    // names are untrusted.
    let mut failed_items = Vec::new();
    let mut items = Vec::new();
    for item in body.shows {
        if !plain_folder(&item.folder_name) {
            failed_items.push(failure(
                &item.folder_name,
                "folder_not_found",
                "The folder is not a sub-folder of the root folder",
            ));
        } else if item.tmdb_id.filter(|id| *id > 0).is_none()
            && item.tvdb_id.filter(|id| *id > 0).is_none()
        {
            failed_items.push(failure(
                &item.folder_name,
                "provider_not_found",
                "Choose the show this folder is",
            ));
        } else {
            items.push(item);
        }
    }
    let disk_root = root.clone();
    let on_disk = tokio::task::spawn_blocking(move || {
        let canonical_root = disk_root.canonicalize().ok();
        items
            .into_iter()
            .map(|item| {
                let files = canonical_root
                    .as_deref()
                    .and_then(|cr| contained_dir(&disk_root, cr, &item.folder_name))
                    .map(|folder| video_files(&folder).unwrap_or_default());
                (item, files)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(failed)?;

    let mut ready = Vec::new();
    for (item, files) in on_disk {
        match files {
            None => failed_items.push(failure(
                &item.folder_name,
                "folder_not_found",
                "The folder does not exist in the root folder",
            )),
            Some(files) if files.is_empty() => failed_items.push(failure(
                &item.folder_name,
                "no_video_file",
                "The folder holds no show video file",
            )),
            Some(_)
                if taken_folders
                    .iter()
                    .any(|name| root_folder::folders_nested(name, &item.folder_name)) =>
            {
                failed_items.push(failure(
                    &item.folder_name,
                    "folder_taken",
                    "Another show or movie in this root folder has the same or a nested folder name",
                ));
            }
            Some(files) => ready.push((item, files)),
        }
    }

    let fetching = provider.clone();
    let fetched = in_parallel(
        ready
            .iter()
            .map(|(item, _)| (item.tmdb_id, item.tvdb_id))
            .collect(),
        move |(tmdb_id, tvdb_id)| {
            let fetching = fetching.clone();
            async move { show_metadata(&*fetching, tmdb_id, tvdb_id).await }
        },
    )
    .await;

    let actor = Actor::of(&state, &caller).await;
    let mut adopted = Vec::new();
    for ((item, files), fetched) in ready.into_iter().zip(fetched) {
        let metadata = match fetched {
            Ok(metadata) => metadata,
            Err(error) if matches!(error, db::shows::ShowError::Db(_)) => {
                return Err(failed(format!("{error:?}")));
            }
            Err(error) => {
                failed_items.push(show_failure(&item.folder_name, &error));
                continue;
            }
        };
        let known = known_episodes(&metadata);
        // The fetch can be answered by the other provider (a TVDB id
        // resolved through TMDB), so record the numbering the fetched
        // episodes carry; a refresh asks that provider only.
        let metadata_provider = metadata
            .numbering_provider(if item.tmdb_id.filter(|id| *id > 0).is_some() {
                "tmdb"
            } else {
                "tvdb"
            })
            .to_owned();
        let mut stored = Vec::new();
        let mut unmatched_file_count = 0usize;
        for file in &files {
            let name = file
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&file.relative_path);
            let folder_season = file_season(&file.relative_path);
            let normal = tv_release::parse(name);
            let leading = tv_release::leading_episode_file(
                name,
                &normal,
                folder_season,
                Some(&metadata.title),
            );
            let bare_leading = leading.is_some();
            let parsed = leading.as_ref().unwrap_or(&normal);
            let episodes =
                match_episode_file(name, parsed, &known, folder_season, Some(&metadata.title));
            if episodes.is_empty() {
                unmatched_file_count += 1;
                continue;
            }
            let quality = if parsed.quality == Quality::Unknown {
                file_quality(&file.relative_path, &item.folder_name)
            } else {
                parsed.quality
            };
            let languages = if bare_leading {
                // The text after the episode number is a title, not a
                // language tag; only the show folder name can name one.
                file_languages("", &item.folder_name)
            } else {
                file_languages(&file.relative_path, &item.folder_name)
            };
            stored.push(db::shows::AdoptedEpisodeFile {
                relative_path: file.relative_path.clone(),
                size: i64::try_from(file.size).unwrap_or(i64::MAX),
                quality_id: quality.id(),
                release_group: parsed.release_group.clone(),
                scene_name: None,
                indexer_flags: None,
                languages,
                episodes,
            });
        }
        let season_folder = files
            .iter()
            .any(|file| in_season_folder(&file.relative_path));
        let series_type = metadata.proposed_series_type.clone();
        let file_count = stored.len();
        let show = {
            let _folder_guard = state
                .grabs
                .acquire_folder(body.root_folder_id, &item.folder_name)
                .await;
            db::shows::create_with_episode_files(
                &state.db,
                db::shows::NewShow {
                    metadata,
                    metadata_provider,
                    root_folder_id: body.root_folder_id,
                    folder_name: item.folder_name.clone(),
                    // Adoption keeps the file layout it found on disk; the
                    // series type is the type proposed from the metadata.
                    series_type,
                    season_folder,
                    monitored: body.monitored,
                    monitor_new_items: body.monitor_new_items.clone(),
                    monitor_option: body.monitor_option.clone(),
                    quality_profile_ids: quality_profile_ids.clone(),
                    tag_ids: Vec::new(),
                },
                &stored,
            )
            .await
        };
        let show = match show {
            Ok(show) => show,
            Err(db::shows::ShowError::Db(error))
                if error.to_string().contains("unknown episode") =>
            {
                failed_items.push(failure(
                    &item.folder_name,
                    "provider_not_found",
                    "A file covers an episode the provider does not list",
                ));
                continue;
            }
            Err(error @ db::shows::ShowError::Db(_)) => return Err(failed(format!("{error:?}"))),
            Err(error) => {
                failed_items.push(show_failure(&item.folder_name, &error));
                continue;
            }
        };
        // `missing` was handled inside the create transaction: either the
        // covered episodes are unmonitored now or nothing was stored.
        let event = Event::new("show.adopted")
            .target("show", show.id)
            .data(json!({
                "title": show.title,
                "tmdbId": show.tmdb_id,
                "tvdbId": show.tvdb_id,
                "folderName": item.folder_name,
            }));
        record(&state, &actor, &ip, event).await;
        crate::events::emit(
            &state,
            "show.added",
            json!({
                "showId": show.id,
                "tmdbId": show.tmdb_id,
                "tvdbId": show.tvdb_id,
                "title": show.title,
                "year": show.year,
                "rootFolderId": body.root_folder_id,
                "libraryId": library_id,
            }),
            &actor.event_actor(),
            Some(&format!("show:{}", show.id)),
        )
        .await;
        // Subtitle files next to the episode files are recorded too, as
        // for an adopted movie.
        let _ = crate::subtitles::scan_show(&state, &show).await;
        state.publish_show_changed_in_library(show.id, library_id);
        taken_folders.insert(root_folder::folder_key(&item.folder_name));
        adopted.push(AdoptedShow {
            folder_name: item.folder_name,
            show_id: show.id,
            file_count,
            unmatched_file_count,
        });
    }
    Ok(Json(ShowAdoptResult {
        adopted,
        failed: failed_items,
    }))
}

/// What one disk rescan did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RescanSummary {
    /// Movie folders that could be read and were reconciled.
    pub movies_scanned: u32,
    /// Movies left untouched because their folder could not be read.
    pub movies_skipped: u32,
    /// Stored files whose file is gone from disk.
    pub files_removed: u32,
    /// Stored files whose size on disk changed or whose stored path was
    /// updated for a case-only rename.
    pub files_updated: u32,
    /// Video files found on disk that the movie did not have stored.
    pub files_added: u32,
    /// New files assigned to a movie profile that had no file.
    pub files_matched: u32,
}

impl std::ops::AddAssign for RescanSummary {
    fn add_assign(&mut self, other: Self) {
        self.movies_scanned += other.movies_scanned;
        self.movies_skipped += other.movies_skipped;
        self.files_removed += other.files_removed;
        self.files_updated += other.files_updated;
        self.files_added += other.files_added;
        self.files_matched += other.files_matched;
    }
}

impl RescanSummary {
    pub(crate) fn changed(&self) -> bool {
        self.files_removed > 0 || self.files_updated > 0 || self.files_added > 0
    }
}

#[derive(Clone, Copy)]
enum RecordedCheck {
    Present(i64),
    Missing,
    Unseen,
}

/// The size of a stored file that still exists at its resolved path, even
/// when the scan rules skip its folder. A symlink at the file itself counts
/// when its target is a file.
fn check_relative_recorded(dir: &FsPath, relative: &str) -> RecordedCheck {
    let Some(path) = crate::movies::movie_file_path(dir, relative) else {
        return RecordedCheck::Missing;
    };
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            RecordedCheck::Present(i64::try_from(metadata.len()).unwrap_or(i64::MAX))
        }
        Ok(_) | Err(_) => RecordedCheck::Missing,
    }
}

fn root_has_entries(root: &FsPath) -> bool {
    let Ok(metadata) = std::fs::metadata(root) else {
        return false;
    };
    if !metadata.is_dir() {
        return false;
    }
    match std::fs::read_dir(root) {
        Ok(mut entries) => entries.next().is_some_and(|entry| entry.is_ok()),
        Err(_) => false,
    }
}

/// An absolute row only counts as gone when its registered movie root folder
/// is readable and has entries. An offline, unmounted or unregistered root
/// folder leaves the row alone.
fn check_absolute_recorded(
    roots: &[db::entities::root_folders::Model],
    relative: &str,
) -> RecordedCheck {
    let Some(resolved) = crate::movies::resolve_absolute_movie_file(roots, relative) else {
        return RecordedCheck::Unseen;
    };
    let size = match std::fs::metadata(&resolved.path) {
        Ok(metadata) if metadata.is_file() => {
            Some(i64::try_from(metadata.len()).unwrap_or(i64::MAX))
        }
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return RecordedCheck::Unseen,
    };
    match size {
        Some(size) => RecordedCheck::Present(size),
        None if root_has_entries(FsPath::new(&resolved.root)) => RecordedCheck::Missing,
        None => RecordedCheck::Unseen,
    }
}

#[cfg(unix)]
fn same_file_on_disk(first: &FsPath, second: &FsPath) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (
        std::fs::symlink_metadata(first),
        std::fs::symlink_metadata(second),
    ) {
        (Ok(first_meta), Ok(second_meta))
            if !first_meta.file_type().is_symlink() && !second_meta.file_type().is_symlink() =>
        {
            first_meta.dev() == second_meta.dev() && first_meta.ino() == second_meta.ino()
        }
        _ => false,
    }
}

#[cfg(windows)]
fn same_file_on_disk(first: &FsPath, second: &FsPath) -> bool {
    match (
        std::fs::symlink_metadata(first),
        std::fs::symlink_metadata(second),
    ) {
        (Ok(first_meta), Ok(second_meta))
            if !first_meta.file_type().is_symlink() && !second_meta.file_type().is_symlink() =>
        {
            same_file::is_same_file(first, second).unwrap_or(false)
        }
        _ => false,
    }
}

/// Lowercases each character and folds Greek final sigma into sigma, so names
/// that differ only in case compare equal on every filesystem.
fn fold_case(name: &str) -> String {
    name.chars()
        .flat_map(char::to_lowercase)
        .map(|character| if character == 'ς' { 'σ' } else { character })
        .collect()
}

/// The on-disk file that `stored` names when only the case differs and the
/// filesystem resolves both names to one file. On a case-sensitive
/// filesystem the old name is missing, so no rename is reported. A target
/// path that the movie has stored already is not taken again.
fn case_only_rename(
    dir: &FsPath,
    stored: &str,
    disk: &[(String, i64)],
    stored_paths: &HashSet<String>,
    claimed: &HashSet<String>,
    same_file: impl Fn(&FsPath, &FsPath) -> bool,
) -> Option<(String, i64)> {
    let folded = fold_case(stored);
    let old = crate::movies::movie_file_path(dir, stored)?;
    disk.iter().find_map(|(path, size)| {
        if path == stored
            || fold_case(path) != folded
            || stored_paths.contains(path)
            || claimed.contains(path)
        {
            return None;
        }
        let new = crate::movies::movie_file_path(dir, path)?;
        same_file(&old, &new).then(|| (path.clone(), *size))
    })
}

/// Reconciles one movie folder with the stored files: a stored file that is
/// gone from disk is removed (so its profile is wanted again), a file at a
/// stored path gets its new size saved, a case-only rename updates the stored
/// path, and a new video file is stored. The largest new files fill the
/// profiles that have no file, primary first, as adoption does; the rest
/// stay unmanaged. Subtitle sidecars of the stored files are then synced, so
/// a sidecar added or deleted by hand shows up.
///
/// A folder that cannot be read — missing, or its disk offline — changes
/// nothing and counts as skipped: a temporarily unseen disk must not wipe
/// the library's records. An empty but readable folder removes every
/// stored file of the movie.
async fn reconcile_movie(
    state: &AppState,
    movie: &db::entities::movies::Model,
) -> Result<(RescanSummary, Option<i32>), String> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::movie_title_lock_key(movie.id))
        .await;
    let mut summary = RescanSummary::default();
    let Some(root) = db::root_folders::find(&state.db, movie.root_folder_id)
        .await
        .map_err(|error| error.to_string())?
    else {
        tracing::warn!(
            movie_id = movie.id,
            "disk rescan: movie without root folder"
        );
        summary.movies_skipped = 1;
        return Ok((summary, None));
    };
    let Some(dir) = crate::movies::movie_dir(&root.path, &movie.folder_name) else {
        tracing::warn!(movie_id = movie.id, "disk rescan: unsafe folder name");
        summary.movies_skipped = 1;
        return Ok((summary, Some(root.library_id)));
    };
    let scan_dir = dir.clone();
    let disk = tokio::task::spawn_blocking(move || video_files(&scan_dir))
        .await
        .map_err(|error| error.to_string())?;
    let disk = match disk {
        Ok(files) => files,
        Err(error) => {
            tracing::warn!(movie_id = movie.id, %error, "disk rescan: folder not readable");
            summary.movies_skipped = 1;
            return Ok((summary, Some(root.library_id)));
        }
    };
    summary.movies_scanned = 1;

    let stored = db::movies::files_of(&state.db, movie.id)
        .await
        .map_err(|error| error.to_string())?;
    let disk_paths: Vec<(String, i64)> = disk
        .iter()
        .map(|file| {
            (
                file.relative_path.clone(),
                i64::try_from(file.size).unwrap_or(i64::MAX),
            )
        })
        .collect();
    let on_disk: HashMap<&str, i64> = disk
        .iter()
        .map(|file| {
            (
                file.relative_path.as_str(),
                i64::try_from(file.size).unwrap_or(i64::MAX),
            )
        })
        .collect();
    // The scan skips extras folders and stops below a fixed depth, so a
    // stored row is also checked at its own path before it is removed. A
    // stored path that differs from an on-disk file only in case is a rename
    // when the filesystem resolves both names to one file; on a
    // case-sensitive filesystem they are two files.
    let needs_check: Vec<(i32, String)> = stored
        .iter()
        .filter(|file| !on_disk.contains_key(file.relative_path.as_str()))
        .map(|file| (file.id, file.relative_path.clone()))
        .collect();
    let roots = if needs_check
        .iter()
        .any(|(_, relative)| crate::import_sources::absolute_file_path(relative))
    {
        db::root_folders::list(&state.db)
            .await
            .map_err(|error| error.to_string())?
    } else {
        Vec::new()
    };
    let stored_paths: HashSet<String> = stored
        .iter()
        .map(|file| file.relative_path.clone())
        .collect();
    let check_dir = dir.clone();
    let (renamed, checked): (HashMap<i32, (String, i64)>, HashMap<i32, RecordedCheck>) =
        tokio::task::spawn_blocking(move || {
            let mut renamed = HashMap::new();
            let mut checked = HashMap::new();
            let mut claimed: HashSet<String> = HashSet::new();
            for (id, relative) in needs_check {
                if crate::import_sources::absolute_file_path(&relative) {
                    checked.insert(id, check_absolute_recorded(&roots, &relative));
                    continue;
                }
                let rename = case_only_rename(
                    &check_dir,
                    &relative,
                    &disk_paths,
                    &stored_paths,
                    &claimed,
                    same_file_on_disk,
                );
                if let Some((path, size)) = rename {
                    claimed.insert(path.clone());
                    renamed.insert(id, (path, size));
                } else {
                    checked.insert(id, check_relative_recorded(&check_dir, &relative));
                }
            }
            (renamed, checked)
        })
        .await
        .map_err(|error| error.to_string())?;
    for file in &stored {
        if let Some((path, size)) = renamed.get(&file.id) {
            db::movies::rename_file(&state.db, file.id, path, *size)
                .await
                .map_err(|error| error.to_string())?;
            summary.files_updated += 1;
            continue;
        }
        let outcome = match on_disk.get(file.relative_path.as_str()).copied() {
            Some(size) => RecordedCheck::Present(size),
            None => checked
                .get(&file.id)
                .copied()
                .unwrap_or(RecordedCheck::Unseen),
        };
        match outcome {
            RecordedCheck::Unseen => {}
            RecordedCheck::Present(size) if size != file.size => {
                db::movies::set_file_size(&state.db, file.id, size)
                    .await
                    .map_err(|error| error.to_string())?;
                summary.files_updated += 1;
            }
            RecordedCheck::Present(_) => {}
            RecordedCheck::Missing => {
                db::movies::delete_file(&state.db, file.id)
                    .await
                    .map_err(|error| error.to_string())?;
                summary.files_removed += 1;
            }
        }
    }

    let known: HashSet<&str> = stored
        .iter()
        .map(|file| file.relative_path.as_str())
        .chain(renamed.values().map(|(path, _)| path.as_str()))
        .collect();
    let fresh: Vec<&DiskFile> = disk
        .iter()
        .filter(|file| !known.contains(file.relative_path.as_str()))
        .collect();
    if !fresh.is_empty() {
        let add: Vec<NewFile> = fresh
            .iter()
            .map(|file| NewFile {
                relative_path: file.relative_path.clone(),
                size: i64::try_from(file.size).unwrap_or(i64::MAX),
                quality_id: file_quality(&file.relative_path, &movie.folder_name).id(),
                languages: file_languages(&file.relative_path, &movie.folder_name),
                scene_name: None,
                release_group: None,
                edition: None,
                indexer_flags: None,
            })
            .collect();
        let applied = db::movies::adopt_files_and_attach(&state.db, movie.id, &add)
            .await
            .map_err(|error| format!("{error:?}"))?;
        summary.files_added += applied.inserted.len() as u32;
        summary.files_matched += applied.attached;
    }

    // Sidecars follow the videos: new ones are recorded, deleted ones are
    // forgotten. A failure here does not undo the video reconciliation.
    if let Err(problem) = crate::subtitles::scan_movie(state, movie).await {
        tracing::warn!(movie_id = movie.id, detail = %problem.title, "disk rescan: subtitle scan failed");
    }
    Ok((summary, Some(root.library_id)))
}

/// Reconciles the movie folders of one root folder, or of every root folder
/// when `root_folder_id` is `None`. A movie whose folder cannot be read is
/// skipped; a database error ends the run.
pub(crate) async fn run(
    state: &AppState,
    root_folder_id: Option<i32>,
) -> Result<RescanSummary, String> {
    let movies = db::movies::list(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let mut summary = RescanSummary::default();
    for movie in &movies {
        if root_folder_id.is_some_and(|id| id != movie.model.root_folder_id) {
            continue;
        }
        let (part, library_id) = reconcile_movie(state, &movie.model).await?;
        if part.changed()
            && let Some(library_id) = library_id
        {
            state.publish_movie_changed_in_library(movie.model.id, library_id);
        }
        summary += part;
    }
    Ok(summary)
}

/// Reconciles the stored files of the movies of one root folder with what
/// is on disk now: files deleted by hand stop counting as present, a file
/// replaced at the same path gets its new size, a stored path whose on-disk
/// name changed only in case is updated, new video files are stored (the
/// largest ones become the file of a profile that has none, the rest are
/// unmanaged) and subtitle sidecars are synced. Nothing in the library is
/// moved, renamed or deleted; stale temporary files are removed. A movie
/// folder that cannot be read is skipped and left as stored.
#[utoipa::path(
    post,
    path = "/api/v1/library/rescan",
    tag = "library",
    request_body = ScanRequest,
    responses(
        (status = 200, description = "What the rescan changed", body = RescanSummary),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "No such root folder", body = Problem),
    )
)]
pub async fn rescan(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<ScanRequest>,
) -> Result<Json<RescanSummary>, Problem> {
    root_path(&state, &caller, body.root_folder_id, db::profiles::MOVIE).await?;
    let summary = run(&state, Some(body.root_folder_id))
        .await
        .map_err(failed)?;
    if summary.changed() {
        let event = Event::new("library.rescanned").data(json!({
            "rootFolderId": body.root_folder_id,
            "moviesScanned": summary.movies_scanned,
            "moviesSkipped": summary.movies_skipped,
            "filesRemoved": summary.files_removed,
            "filesUpdated": summary.files_updated,
            "filesAdded": summary.files_added,
            "filesMatched": summary.files_matched,
        }));
        record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    }
    Ok(Json(summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn same_file_on_disk_refuses_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.mkv");
        std::fs::write(&real, b"video").unwrap();
        let link = dir.path().join("link.mkv");
        symlink(&real, &link).unwrap();
        assert!(same_file_on_disk(&real, &real));
        assert!(!same_file_on_disk(&real, &link));
        assert!(!same_file_on_disk(&link, &real));
        assert!(!same_file_on_disk(&link, &link));
    }

    #[test]
    fn fold_case_treats_greek_sigma_forms_as_equal() {
        assert_eq!(fold_case("Σ"), fold_case("ς"));
        assert_eq!(fold_case("ΟΣ"), fold_case("ος"));
        assert_eq!(fold_case("ΟΣΟΣ"), fold_case("οσος"));
    }

    #[test]
    fn case_only_rename_matches_the_same_file_on_a_case_insensitive_filesystem() {
        let disk = [("FILM.MKV".to_owned(), 10)];
        let found = case_only_rename(
            FsPath::new("/movies/Film (2020)"),
            "Film.mkv",
            &disk,
            &set(&["Film.mkv"]),
            &HashSet::new(),
            |_, _| true,
        );
        assert_eq!(found, Some(("FILM.MKV".to_owned(), 10)));
    }

    #[test]
    fn case_only_rename_keeps_a_separate_file_on_a_case_sensitive_filesystem() {
        let disk = [("FILM.MKV".to_owned(), 10)];
        let found = case_only_rename(
            FsPath::new("/movies/Film (2020)"),
            "Film.mkv",
            &disk,
            &set(&["Film.mkv"]),
            &HashSet::new(),
            |_, _| false,
        );
        assert_eq!(found, None);
    }

    #[test]
    fn case_only_rename_does_not_replace_a_path_the_movie_already_stores() {
        let disk = [("FILM.MKV".to_owned(), 10)];
        let found = case_only_rename(
            FsPath::new("/movies/Film (2020)"),
            "Film.mkv",
            &disk,
            &set(&["Film.mkv", "FILM.MKV"]),
            &HashSet::new(),
            |_, _| true,
        );
        assert_eq!(found, None);
    }

    #[test]
    fn case_only_rename_ignores_a_file_that_another_row_claimed() {
        let disk = [("FILM.MKV".to_owned(), 10)];
        let found = case_only_rename(
            FsPath::new("/movies/Film (2020)"),
            "Film.mkv",
            &disk,
            &set(&["Film.mkv"]),
            &set(&["FILM.MKV"]),
            |_, _| true,
        );
        assert_eq!(found, None);
    }
    #[tokio::test]
    async fn a_rescan_waits_for_the_title_lock() {
        use std::time::Duration;

        let (db, _db_dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let media = tempfile::tempdir().unwrap();
        let root = db::root_folders::create_for_kind(
            &state.db,
            media.path().to_string_lossy().into_owned(),
            db::profiles::MOVIE,
        )
        .await
        .unwrap();
        let profile = db::profiles::list_for_kind(&state.db, db::profiles::MOVIE)
            .await
            .unwrap()
            .into_iter()
            .find(|profile| profile.name == "Any")
            .unwrap();
        let movie = db::movies::create(
            &state.db,
            StoredNew {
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
        std::fs::create_dir_all(media.path().join("The Matrix (1999)")).unwrap();
        let guard = state
            .grabs
            .acquire(&crate::grab::movie_title_lock_key(movie.model.id))
            .await;
        let task_state = state.clone();
        let root_id = root.id;
        let mut task = tokio::spawn(async move { run(&task_state, Some(root_id)).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut task)
                .await
                .is_err(),
            "the rescan waits for the movie title lock"
        );
        drop(guard);
        let summary = task.await.unwrap().unwrap();
        assert_eq!(summary.movies_scanned, 1);
    }
}
