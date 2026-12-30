//! The movies resource (docs/05-api.md, docs/09-filesystem.md): add by TMDB
//! id, edit, tags, quality profiles and files.

use std::path::{Component, Path as FsPath, PathBuf};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use db::entities::{movie_files, movies, root_folders};
use db::movies::{Metadata, Movie as Stored, MovieError, NewMovie as StoredNew, Patch};
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::metadata::MetadataError;
use unseenarr_core::permission::Permission;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{
    Caller, LibraryAdd, LibraryDelete, LibraryEdit, LibraryRead, Require, allowed_root_folders,
    ensure_root_folder_access,
};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::import_sources::{absolute_file_path, relative_to};
use crate::tmdb::{client, provider_error};

pub(crate) const AVAILABILITIES: [&str; 3] = ["announced", "inCinemas", "released"];

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieProfile {
    /// The id of this attachment, as `DELETE /movies/{id}/profiles/{pid}`
    /// and `primaryProfileId` use it. Not the quality profile id.
    id: i32,
    quality_profile_id: i32,
    is_primary: bool,
    /// The managed file of this profile, if it has one.
    file_id: Option<i32>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Movie {
    id: i32,
    tmdb_id: i32,
    imdb_id: Option<String>,
    title: String,
    original_title: Option<String>,
    sort_title: String,
    year: i32,
    overview: Option<String>,
    /// Minutes.
    runtime: Option<i32>,
    /// `tba`, `announced`, `released` or `deleted`.
    status: String,
    in_cinemas: Option<String>,
    digital_release: Option<String>,
    physical_release: Option<String>,
    /// Path on TMDB's image host; the browser loads the image.
    poster_path: Option<String>,
    /// The collection the movie belongs to.
    collection_id: Option<i32>,
    root_folder_id: i32,
    /// The movie's folder inside the root folder.
    folder_name: String,
    monitored: bool,
    /// `announced`, `inCinemas` or `released`.
    minimum_availability: String,
    tags: Vec<i32>,
    /// The primary profile first.
    profiles: Vec<MovieProfile>,
    added_at: String,
    updated_at: String,
}

impl From<Stored> for Movie {
    fn from(stored: Stored) -> Self {
        let m = stored.model;
        Self {
            id: m.id,
            tmdb_id: m.tmdb_id,
            imdb_id: m.imdb_id,
            title: m.title,
            original_title: m.original_title,
            sort_title: m.sort_title,
            year: m.year,
            overview: m.overview,
            runtime: m.runtime,
            status: m.status,
            in_cinemas: m.in_cinemas,
            digital_release: m.digital_release,
            physical_release: m.physical_release,
            poster_path: m.poster_path,
            collection_id: m.collection_id,
            root_folder_id: m.root_folder_id,
            folder_name: m.folder_name,
            monitored: m.monitored,
            minimum_availability: m.minimum_availability,
            tags: stored.tags,
            profiles: stored
                .profiles
                .into_iter()
                .map(|p| MovieProfile {
                    id: p.id,
                    quality_profile_id: p.quality_profile_id,
                    is_primary: p.is_primary,
                    file_id: p.file_id,
                })
                .collect(),
            added_at: m.added_at,
            updated_at: m.updated_at,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_availability() -> String {
    "released".to_owned()
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewMovie {
    tmdb_id: i32,
    root_folder_id: i32,
    /// One or more quality profiles. The first is the primary profile.
    quality_profile_ids: Vec<i32>,
    #[serde(default = "default_true")]
    monitored: bool,
    #[serde(default = "default_availability")]
    minimum_availability: String,
    #[serde(default)]
    tags: Vec<i32>,
    /// Search for the movie at once after adding it. Default `false`.
    /// Needs `search:run` in the root folder's library: without it the
    /// movie is added without searching. The compat API's `searchForMovie`
    /// behaves the same way.
    #[serde(default)]
    search_on_add: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoviePatch {
    monitored: Option<bool>,
    minimum_availability: Option<String>,
    /// Replaces the whole tag set.
    tags: Option<Vec<i32>>,
    /// Makes this profile attachment (`profiles[].id`) the primary one.
    primary_profile_id: Option<i32>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewMovieProfile {
    quality_profile_id: i32,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct DeleteParams {
    /// Also delete the movie's folder on disk. Default `false`.
    delete_files: Option<bool>,
    /// Put the movie on the import exclusion list, so no add path re-adds
    /// it. Default `false`.
    add_import_exclusion: Option<bool>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieFile {
    id: i32,
    /// Relative to the movie's folder, or the absolute path of a file kept
    /// outside the movie folder.
    relative_path: String,
    /// Bytes.
    size: i64,
    quality_id: i32,
    release_group: Option<String>,
    edition: Option<String>,
    scene_name: Option<String>,
    /// Lowercase ISO 639-1 language codes (or `"multi"`) stored on the file.
    languages: Vec<String>,
    /// The profile this file belongs to. Absent for an unmanaged file.
    movie_profile_id: Option<i32>,
    managed: bool,
    added_at: String,
}

impl From<movie_files::Model> for MovieFile {
    fn from(file: movie_files::Model) -> Self {
        let languages = file
            .languages
            .as_ref()
            .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
            .unwrap_or_default();
        Self {
            id: file.id,
            relative_path: file.relative_path,
            size: file.size,
            quality_id: file.quality_id,
            release_group: file.release_group,
            edition: file.edition,
            scene_name: file.scene_name,
            languages,
            managed: file.movie_profile_id.is_some(),
            movie_profile_id: file.movie_profile_id,
            added_at: file.added_at,
        }
    }
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "movies");
    Problem::internal()
}

fn movie_error(error: MovieError) -> Problem {
    match error {
        MovieError::NotFound => Problem::not_found(),
        MovieError::TmdbTaken => Problem::conflict("movie_exists", "The movie is already added"),
        MovieError::Excluded => Problem::conflict(
            "movie_excluded",
            "The movie is on the import exclusion list",
        ),
        MovieError::FolderTaken => Problem::conflict(
            "folder_taken",
            "Another movie or show in this root folder has the same folder name or a nested folder",
        ),
        MovieError::UnknownReference => {
            Problem::validation("primaryProfileId", "must be a profile of this movie")
        }
        MovieError::ProfileTaken => Problem::conflict(
            "profile_taken",
            "The movie has this quality profile already",
        ),
        MovieError::PrimaryProfile => Problem::conflict(
            "primary_profile",
            "Make another profile primary before removing the primary profile",
        ),
        MovieError::LastProfile => {
            Problem::conflict("last_profile", "A movie keeps at least one profile")
        }
        MovieError::ActiveDownloads(active) => {
            crate::downloads::active_downloads_problem("movie profile", &active)
        }
        MovieError::Db(error) => failed(error),
    }
}

async fn load(state: &AppState, id: i32) -> Result<Stored, Problem> {
    db::movies::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

pub(crate) fn check_availability(value: &str) -> Result<(), Problem> {
    if AVAILABILITIES.contains(&value) {
        Ok(())
    } else {
        Err(Problem::validation(
            "minimumAvailability",
            "must be `announced`, `inCinemas` or `released`",
        ))
    }
}

pub(crate) async fn check_tags(state: &AppState, ids: &[i32]) -> Result<(), Problem> {
    for id in ids {
        if db::tags::find(&state.db, *id)
            .await
            .map_err(failed)?
            .is_none()
        {
            return Err(Problem::validation("tags", "must be ids of existing tags"));
        }
    }
    Ok(())
}

pub(crate) async fn check_profile(state: &AppState, id: i32, field: &str) -> Result<(), Problem> {
    check_profile_for_kind(state, id, field, db::profiles::MOVIE).await
}

/// Checks that `id` is an existing quality profile of `media_kind`.
pub(crate) async fn check_profile_for_kind(
    state: &AppState,
    id: i32,
    field: &str,
    media_kind: &str,
) -> Result<(), Problem> {
    let found = db::profiles::find(&state.db, id).await.map_err(failed)?;
    if !found.is_some_and(|profile| profile.media_kind == media_kind) {
        return Err(Problem::validation(
            field,
            "must be ids of existing quality profiles for this kind of media",
        ));
    }
    Ok(())
}

/// The folder of a movie on disk, or `None` when the stored name would lead
/// out of the root folder. A folder template with a `/` stores a name with
/// several parts, so any number of normal parts is accepted here.
pub(crate) fn movie_dir(root: &str, folder_name: &str) -> Option<PathBuf> {
    path_inside(FsPath::new(root), folder_name)
}

/// Whether a parent folder of `folder_name` below `root` is a symlink. A
/// delete with files refuses such a folder so it cannot discard a folder
/// outside the root through the link.
pub(crate) fn folder_parent_has_symlink(root: &str, folder_name: &str) -> bool {
    let mut parts = Vec::new();
    for component in FsPath::new(folder_name).components() {
        let Component::Normal(part) = component else {
            return true;
        };
        parts.push(part.to_string_lossy().into_owned());
    }
    if parts.len() <= 1 {
        return false;
    }
    let mut current = PathBuf::from(root);
    for part in &parts[..parts.len() - 1] {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        }
    }
    false
}

/// A file below the movie's folder, or `None` for a path that is absolute,
/// climbs out, or passes through a symlinked folder below `dir`. A symlink
/// as the final file is allowed, because writes and deletes replace or
/// remove the link itself.
pub(crate) fn movie_file_path(dir: &FsPath, relative: &str) -> Option<PathBuf> {
    let path = path_inside(dir, relative)?;
    (!has_symlink_dir_below(dir, relative)).then_some(path)
}

/// Whether `relative` is a path of normal components only, without
/// joining it to a folder on disk.
pub(crate) fn relative_path_is_safe(relative: &str) -> bool {
    path_inside(FsPath::new(""), relative).is_some()
}

/// True when an existing folder component of `relative` below `dir` is a
/// symlink, or when the final symlink points at a folder. `dir` itself and
/// its parents may be symlinks; only components below it are checked.
fn has_symlink_dir_below(dir: &FsPath, relative: &str) -> bool {
    let mut components = FsPath::new(relative).components();
    let Some(Component::Normal(last)) = components.next_back() else {
        return true;
    };
    let mut current = dir.to_path_buf();
    for component in components {
        let Component::Normal(part) = component else {
            return true;
        };
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        }
    }
    current.push(last);
    std::fs::symlink_metadata(&current).is_ok_and(|metadata| metadata.file_type().is_symlink())
        && std::fs::metadata(&current).is_ok_and(|metadata| metadata.is_dir())
}

/// `base` joined with `relative` when `relative` is a non-empty path of
/// normal components only. Component parsing normalizes `a/./b` to two
/// normal parts, so it stays inside. A leading `./x` keeps its `.` part
/// and is refused.
fn path_inside(base: &FsPath, relative: &str) -> Option<PathBuf> {
    let parts = FsPath::new(relative).components();
    let inside = parts.clone().next().is_some()
        && parts
            .into_iter()
            .all(|part| matches!(part, Component::Normal(_)));
    inside.then(|| base.join(relative))
}

/// A stored movie or episode file resolved to its place on disk.
pub(crate) struct ResolvedStoredFile {
    /// The root folder that holds the file.
    pub(crate) root_folder_id: i32,
    pub(crate) root: String,
    pub(crate) path: PathBuf,
    /// The path below `root`, with `/` between parts.
    pub(crate) root_relative: String,
    /// The title folder, when the stored path is relative to it.
    pub(crate) folder_dir: Option<PathBuf>,
}

/// A stored movie or episode subtitle resolved to its place on disk.
pub(crate) struct ResolvedMovieSidecar {
    pub(crate) root_folder_id: i32,
    pub(crate) root: String,
    pub(crate) path: PathBuf,
}

/// The root folder of `media_kind` with the longest trimmed path that
/// contains `relative`.
fn longest_root<'a>(
    roots: &'a [root_folders::Model],
    relative: &str,
    media_kind: &str,
) -> Option<(&'a root_folders::Model, String)> {
    let mut best: Option<(&root_folders::Model, String)> = None;
    for folder in roots {
        if folder.media_kind != media_kind {
            continue;
        }
        let Some(rest) = relative_to(&folder.path, relative) else {
            continue;
        };
        let length = folder.path.trim_end_matches(['/', '\\']).len();
        let better = best
            .as_ref()
            .is_none_or(|(current, _)| length > current.path.trim_end_matches(['/', '\\']).len());
        if better {
            best = Some((folder, rest));
        }
    }
    best
}

#[cfg(test)]
fn longest_movie_root<'a>(
    roots: &'a [root_folders::Model],
    relative: &str,
) -> Option<(&'a root_folders::Model, String)> {
    longest_root(roots, relative, db::profiles::MOVIE)
}

/// Resolves an absolute stored file path inside a root folder of
/// `media_kind`. The path must stay below the root folder and must not pass
/// through a symlinked directory below it.
pub(crate) fn resolve_absolute_file(
    roots: &[root_folders::Model],
    relative: &str,
    media_kind: &str,
) -> Option<ResolvedStoredFile> {
    if !absolute_file_path(relative) {
        return None;
    }
    let (folder, rest) = longest_root(roots, relative, media_kind)?;
    if has_symlink_dir_below(FsPath::new(&folder.path), &rest) {
        return None;
    }
    let path = FsPath::new(&folder.path).join(&rest);
    Some(ResolvedStoredFile {
        root_folder_id: folder.id,
        root: folder.path.clone(),
        path,
        root_relative: rest,
        folder_dir: None,
    })
}

/// Resolves an absolute stored movie file path inside a movie root folder.
pub(crate) fn resolve_absolute_movie_file(
    roots: &[root_folders::Model],
    relative: &str,
) -> Option<ResolvedStoredFile> {
    resolve_absolute_file(roots, relative, db::profiles::MOVIE)
}

fn root_relative_path(root: &str, path: &FsPath, fallback: &str) -> String {
    path.strip_prefix(FsPath::new(root))
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .filter(|relative| !relative.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

/// Resolves a stored file path of `media_kind`. A relative path stays inside
/// the title folder. An absolute path must stay inside a root folder of that
/// kind and must not pass through a symlinked directory below it.
pub(crate) fn resolve_stored_file(
    roots: &[root_folders::Model],
    root: &str,
    root_folder_id: i32,
    dir: Option<&FsPath>,
    relative: &str,
    media_kind: &str,
) -> Option<ResolvedStoredFile> {
    if absolute_file_path(relative) {
        return resolve_absolute_file(roots, relative, media_kind);
    }
    let dir = dir?;
    let path = movie_file_path(dir, relative)?;
    let root_relative = root_relative_path(root, &path, relative);
    Some(ResolvedStoredFile {
        root_folder_id,
        root: root.to_owned(),
        path,
        root_relative,
        folder_dir: Some(dir.to_path_buf()),
    })
}

/// Resolves a stored movie file path.
pub(crate) fn resolve_stored_movie_file(
    roots: &[root_folders::Model],
    root: &str,
    root_folder_id: i32,
    dir: Option<&FsPath>,
    relative: &str,
) -> Option<ResolvedStoredFile> {
    resolve_stored_file(
        roots,
        root,
        root_folder_id,
        dir,
        relative,
        db::profiles::MOVIE,
    )
}

/// Resolves a stored episode file path.
pub(crate) fn resolve_stored_episode_file(
    roots: &[root_folders::Model],
    root: &str,
    root_folder_id: i32,
    dir: Option<&FsPath>,
    relative: &str,
) -> Option<ResolvedStoredFile> {
    resolve_stored_file(
        roots,
        root,
        root_folder_id,
        dir,
        relative,
        db::profiles::SHOW,
    )
}

/// Resolves a subtitle path of a stored file of `media_kind`. An absolute
/// subtitle path resolves like the video file itself. A relative one stays
/// inside the title folder, or next to an absolute video file under its root
/// folder.
fn resolve_sidecar(
    roots: &[root_folders::Model],
    root: &str,
    root_folder_id: i32,
    dir: Option<&FsPath>,
    video_relative: &str,
    sidecar_relative: &str,
    media_kind: &str,
) -> Option<ResolvedMovieSidecar> {
    if absolute_file_path(sidecar_relative) {
        let resolved = resolve_absolute_file(roots, sidecar_relative, media_kind)?;
        return Some(ResolvedMovieSidecar {
            root_folder_id: resolved.root_folder_id,
            root: resolved.root,
            path: resolved.path,
        });
    }
    let video = resolve_stored_file(roots, root, root_folder_id, dir, video_relative, media_kind)?;
    let path = if let Some(folder_dir) = &video.folder_dir {
        movie_file_path(folder_dir, sidecar_relative)?
    } else {
        let folder = video
            .root_relative
            .rsplit_once(['/', '\\'])
            .map(|(folder, _)| folder)
            .unwrap_or("");
        if !folder.is_empty()
            && (sidecar_relative.starts_with(&format!("{folder}/"))
                || sidecar_relative.starts_with(&format!("{folder}\\")))
        {
            movie_file_path(FsPath::new(&video.root), sidecar_relative)?
        } else {
            let parent = video.path.parent()?;
            movie_file_path(parent, sidecar_relative)?
        }
    };
    Some(ResolvedMovieSidecar {
        root_folder_id: video.root_folder_id,
        root: video.root,
        path,
    })
}

/// Resolves a subtitle path of a stored movie file.
pub(crate) fn resolve_movie_sidecar(
    roots: &[root_folders::Model],
    root: &str,
    root_folder_id: i32,
    dir: Option<&FsPath>,
    video_relative: &str,
    sidecar_relative: &str,
) -> Option<ResolvedMovieSidecar> {
    resolve_sidecar(
        roots,
        root,
        root_folder_id,
        dir,
        video_relative,
        sidecar_relative,
        db::profiles::MOVIE,
    )
}

/// Resolves a subtitle path of a stored episode file.
pub(crate) fn resolve_episode_sidecar(
    roots: &[root_folders::Model],
    root: &str,
    root_folder_id: i32,
    dir: Option<&FsPath>,
    video_relative: &str,
    sidecar_relative: &str,
) -> Option<ResolvedMovieSidecar> {
    resolve_sidecar(
        roots,
        root,
        root_folder_id,
        dir,
        video_relative,
        sidecar_relative,
        db::profiles::SHOW,
    )
}

pub(crate) fn file_outside_library(path: &str) -> Problem {
    let mut problem = Problem::conflict(
        "file_outside_library",
        "The file is outside the library folders",
    );
    problem.detail = Some(format!(
        "Nothing was deleted because the recorded path {path:?} is outside the allowed library folders."
    ));
    problem
}

/// A stored movie file outside the movie folder, with its subtitles prepared
/// for discard.
pub(crate) struct OutsideMovieFile {
    pub(crate) root_folder_id: i32,
    pub(crate) root: String,
    pub(crate) path: PathBuf,
    pub(crate) relative_path: String,
    pub(crate) subtitles: Option<crate::subtitles::SubtitleDiscard>,
}

/// Resolves the stored files of a movie that lie outside its movie folder and
/// prepares their subtitle discards. Files that cannot be resolved inside a
/// movie root folder are left on disk.
pub(crate) async fn outside_movie_files_to_discard(
    state: &AppState,
    root: &str,
    root_folder_id: i32,
    dir: Option<&FsPath>,
    movie_id: i32,
) -> Result<Vec<OutsideMovieFile>, Problem> {
    let files = db::movies::files_of(&state.db, movie_id)
        .await
        .map_err(failed)?;
    let roots = db::root_folders::list(&state.db).await.map_err(failed)?;
    let resolve_roots = roots.clone();
    let resolve_root = root.to_owned();
    let dir_owned = dir.map(FsPath::to_path_buf);
    let resolved = tokio::task::spawn_blocking(move || {
        let mut outside = Vec::new();
        for file in &files {
            let Some(resolved) = resolve_stored_movie_file(
                &resolve_roots,
                &resolve_root,
                root_folder_id,
                dir_owned.as_deref(),
                &file.relative_path,
            ) else {
                tracing::warn!(
                    file = file.id,
                    path = %file.relative_path,
                    "movie delete: kept a file that cannot be resolved inside a movie root folder"
                );
                continue;
            };
            if resolved.folder_dir.is_some() {
                continue;
            }
            if dir_owned
                .as_deref()
                .is_some_and(|dir| resolved.path.starts_with(dir))
            {
                continue;
            }
            outside.push((
                file.id,
                file.added_at.clone(),
                file.relative_path.clone(),
                resolved,
            ));
        }
        outside
    })
    .await
    .map_err(|error| failed(error.to_string()))?;
    let mut result = Vec::with_capacity(resolved.len());
    for (file_id, added_at, relative_path, resolved) in resolved {
        let subtitles = crate::subtitles::SubtitleDiscard::prepare_stored(
            &state.db,
            &roots,
            root,
            root_folder_id,
            None,
            crate::subtitles::VideoFile {
                target: db::subtitles::Target::MovieFile(file_id),
                relative_path: &relative_path,
                added_at: &added_at,
            },
            crate::subtitles::HistoryOwner::Movie(movie_id),
            &[],
            crate::subtitles::DiscardTarget::State(state),
        )
        .await
        .map_err(|error| match error {
            crate::subtitles::DiscardSubtitlesError::Discard(error) => {
                crate::recycle_bin::discard_failed(error)
            }
            error => failed(error),
        })?;
        result.push(OutsideMovieFile {
            root_folder_id: resolved.root_folder_id,
            root: resolved.root,
            path: resolved.path,
            relative_path,
            subtitles: Some(subtitles),
        });
    }
    Ok(result)
}

/// Removes empty parent folders of `path` up to, never including, `movie_dir`.
pub(crate) fn prune_empty_parents(path: &FsPath, movie_dir: &FsPath) {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir == movie_dir || !dir.starts_with(movie_dir) {
            break;
        }
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => break,
        }
        current = dir.parent();
    }
}

/// Every movie, by sort title.
#[utoipa::path(
    get,
    path = "/api/v1/movies",
    tag = "movies",
    responses(
        (status = 200, description = "The library", body = Vec<Movie>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_movies(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Movie>>, Problem> {
    let allowed = allowed_root_folders(&state, &caller, Permission::LibraryRead).await?;
    let movies = db::movies::list(&state.db).await.map_err(failed)?;
    let movies = match allowed {
        None => movies,
        Some(allowed) => movies
            .into_iter()
            .filter(|movie| allowed.contains(&movie.model.root_folder_id))
            .collect(),
    };
    Ok(Json(movies.into_iter().map(Movie::from).collect()))
}

/// One movie.
#[utoipa::path(
    get,
    path = "/api/v1/movies/{id}",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id")),
    responses(
        (status = 200, description = "The movie", body = Movie),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
    )
)]
pub async fn get_movie(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<Movie>, Problem> {
    let stored = load(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryRead,
        stored.model.root_folder_id,
    )
    .await?;
    Ok(Json(stored.into()))
}

/// Adds a movie by TMDB id. Unseenarr fetches the metadata and names the movie
/// folder with the default template `{Movie Title} ({Release Year})`.
#[utoipa::path(
    post,
    path = "/api/v1/movies",
    tag = "movies",
    request_body = NewMovie,
    responses(
        (status = 201, description = "The new movie", body = Movie),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The movie is already added (`movie_exists`), on the import exclusion list (`movie_excluded`), its folder name is taken (`folder_taken`) or the TMDB key is not set (`tmdb_not_configured`)", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
        (status = 502, description = "TMDB failed or refused the key", body = Problem),
    )
)]
pub async fn create_movie(
    caller: Require<LibraryAdd>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewMovie>,
) -> Result<(StatusCode, Json<Movie>), Problem> {
    if body.quality_profile_ids.is_empty() {
        return Err(Problem::validation(
            "qualityProfileIds",
            "must hold at least one quality profile",
        ));
    }
    check_availability(&body.minimum_availability)?;
    let root = db::root_folders::find(&state.db, body.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| Problem::validation("rootFolderId", "must be the id of a root folder"))?;
    if !caller.allows_in_library(Permission::LibraryAdd, root.library_id) {
        return Err(Problem::not_found());
    }
    crate::root_folders::check_kind(&root, db::profiles::MOVIE, "rootFolderId")?;
    for id in &body.quality_profile_ids {
        check_profile(&state, *id, "qualityProfileIds").await?;
    }
    check_tags(&state, &body.tags).await?;
    if db::movies::find_by_tmdb_id(&state.db, body.tmdb_id)
        .await
        .map_err(failed)?
        .is_some()
    {
        return Err(movie_error(MovieError::TmdbTaken));
    }
    if db::import_exclusions::is_movie_excluded(&state.db, body.tmdb_id)
        .await
        .map_err(failed)?
    {
        return Err(movie_error(MovieError::Excluded));
    }

    let provider = client(&state).await?;
    let details = match provider.details(body.tmdb_id).await {
        Ok(details) => details,
        Err(MetadataError::NotFound) => {
            return Err(Problem::validation("tmdbId", "is not a movie on TMDB"));
        }
        Err(error) => return Err(provider_error(error)),
    };
    let metadata = Metadata::from_details(&details).ok_or_else(|| {
        Problem::validation("tmdbId", "has no release date on TMDB yet, so no year")
    })?;
    let collection = details.collection.as_ref().map(|c| c.name.as_str());
    let folder_name = crate::naming_settings::movie_folder(&state, &metadata, collection).await?;
    let collection_id = match &details.collection {
        Some(reference) => Some(
            db::collections::ensure(&state.db, provider.as_ref(), reference)
                .await
                .map_err(failed)?,
        ),
        None => None,
    };
    let created = {
        let _folder_guard = state.grabs.acquire_folder(root.id, &folder_name).await;
        db::movies::create(
            &state.db,
            StoredNew {
                metadata,
                root_folder_id: root.id,
                folder_name,
                monitored: body.monitored,
                minimum_availability: body.minimum_availability,
                collection_id,
            },
            &body.quality_profile_ids,
            &body.tags,
        )
        .await
        .map_err(movie_error)?
    };
    let actor = Actor::of(&state, &caller).await;
    let event = Event::new("movie.created")
        .target("movie", created.model.id)
        .data(json!({ "title": created.model.title, "tmdbId": created.model.tmdb_id }));
    record(&state, &actor, &ip, event).await;
    crate::events::emit(
        &state,
        "movie.added",
        json!({
            "movieId": created.model.id,
            "tmdbId": created.model.tmdb_id,
            "title": created.model.title,
            "year": created.model.year,
            "rootFolderId": root.id,
            "libraryId": root.library_id,
        }),
        &actor.event_actor(),
        Some(&format!("movie:{}", created.model.id)),
    )
    .await;
    state.publish_movie_changed_in_library(created.model.id, root.library_id);
    if body.search_on_add && created.model.monitored {
        // Searching needs `search:run` for the movie's library, on top of
        // the `library:add` this route already required. Without it the
        // movie stays added and no search runs, as in the compat add.
        if caller.allows_in_library(Permission::SearchRun, root.library_id) {
            // Indexers can be slow or down. The response must not wait for them.
            let state = state.clone();
            let created = created.clone();
            let search_actor = crate::events::actor_of(&caller);
            let shutdown = state.shutdown.clone();
            tokio::spawn(async move {
                if shutdown.is_cancelled() {
                    tracing::info!(
                        movie_id = created.model.id,
                        "search on add skipped because shutdown has begun"
                    );
                    return;
                }
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        tracing::info!(
                            movie_id = created.model.id,
                            "search on add interrupted by shutdown"
                        );
                    }
                    () = async {
                        if crate::automation::paused(&state).await {
                            tracing::info!(
                                movie_id = created.model.id,
                                "search on add skipped because automation is paused"
                            );
                            return;
                        }
                        if let Err(problem) =
                            crate::missing_search::search_movie(&state, &created, &search_actor).await
                        {
                            tracing::warn!(
                                movie_id = created.model.id,
                                detail = %problem.title,
                                "search on add failed"
                            );
                        }
                    } => {}
                }
            });
        } else {
            tracing::warn!(
                movie_id = created.model.id,
                "search on add skipped, caller lacks `search:run` in the movie's library"
            );
        }
    }
    Ok((StatusCode::CREATED, Json(created.into())))
}

/// Changes the monitored state, the minimum availability, the tags or the
/// primary profile of a movie.
#[utoipa::path(
    patch,
    path = "/api/v1/movies/{id}",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id")),
    request_body = MoviePatch,
    responses(
        (status = 200, description = "The changed movie", body = Movie),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_movie(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<MoviePatch>,
) -> Result<Json<Movie>, Problem> {
    if let Some(value) = &body.minimum_availability {
        check_availability(value)?;
    }
    if let Some(tags) = &body.tags {
        check_tags(&state, tags).await?;
    }
    let before_stored = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        before_stored.model.root_folder_id,
    )
    .await?;
    let before = Movie::from(before_stored);
    let updated = Movie::from(
        db::movies::update(
            &state.db,
            id,
            Patch {
                monitored: body.monitored,
                minimum_availability: body.minimum_availability,
                tags: body.tags,
                primary_profile_id: body.primary_profile_id,
            },
        )
        .await
        .map_err(movie_error)?,
    );
    let primary = |movie: &Movie| movie.profiles.first().map(|p| p.id);
    let changes = Changes::new()
        .field("monitored", before.monitored, updated.monitored)
        .field(
            "minimumAvailability",
            &before.minimum_availability,
            &updated.minimum_availability,
        )
        .field("tags", &before.tags, &updated.tags)
        .field("primaryProfileId", primary(&before), primary(&updated));
    let event = Event::new("movie.updated")
        .target("movie", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_movie_changed_in_library(id, library_id);
    Ok(Json(updated))
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieBulkPatch {
    /// Ids of the movies to change. Duplicates are ignored. The change is
    /// applied to every movie or to none of them.
    ids: Vec<i32>,
    monitored: Option<bool>,
    minimum_availability: Option<String>,
    /// Replaces the whole tag set of every movie. Cannot be combined with
    /// `addTags` or `removeTags`.
    tags: Option<Vec<i32>>,
    /// Tag ids added to every movie's tag set.
    add_tags: Option<Vec<i32>>,
    /// Tag ids removed from every movie's tag set. An id in both lists is
    /// removed.
    remove_tags: Option<Vec<i32>>,
    /// Makes this quality profile the primary profile of every movie,
    /// attaching it first when a movie does not have it yet. Attaching
    /// needs `library:add` in the movie's library.
    quality_profile_id: Option<i32>,
}

/// Changes the same fields of many movies at once. Every id must name a
/// movie in a library the caller may edit; one missing or out-of-scope id
/// refuses the whole request and changes nothing. The root folder is not
/// changed: it is set when the movie is added (docs/05-api.md).
#[utoipa::path(
    post,
    path = "/api/v1/movies/bulk-edit",
    tag = "movies",
    request_body = MovieBulkPatch,
    responses(
        (status = 200, description = "The changed movies, in the order of `ids`", body = Vec<Movie>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie, or a movie outside the caller's libraries", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn bulk_update_movies(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<MovieBulkPatch>,
) -> Result<Json<Vec<Movie>>, Problem> {
    let mut ids: Vec<i32> = Vec::new();
    for id in &body.ids {
        if *id <= 0 {
            return Err(Problem::validation("ids", "must be positive movie ids"));
        }
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    if ids.is_empty() {
        return Err(Problem::validation(
            "ids",
            "must hold at least one movie id",
        ));
    }
    let add_tags = body.add_tags.clone().unwrap_or_default();
    let remove_tags = body.remove_tags.clone().unwrap_or_default();
    if body.tags.is_some() && (!add_tags.is_empty() || !remove_tags.is_empty()) {
        return Err(Problem::validation(
            "tags",
            "cannot be combined with `addTags` or `removeTags`",
        ));
    }
    if let Some(value) = &body.minimum_availability {
        check_availability(value)?;
    }
    let mut tag_ids: Vec<i32> = body.tags.clone().unwrap_or_default();
    tag_ids.extend(add_tags.iter().copied());
    tag_ids.extend(remove_tags.iter().copied());
    check_tags(&state, &tag_ids).await?;
    if let Some(profile_id) = body.quality_profile_id {
        check_profile(&state, profile_id, "qualityProfileId").await?;
    }
    let stored = db::movies::find_by_ids(&state.db, &ids)
        .await
        .map_err(failed)?;
    if stored.len() != ids.len() {
        return Err(Problem::not_found());
    }
    let mut by_id: std::collections::HashMap<i32, Stored> = stored
        .into_iter()
        .map(|movie| (movie.model.id, movie))
        .collect();
    let mut ordered: Vec<Stored> = Vec::with_capacity(ids.len());
    for id in &ids {
        ordered.push(by_id.remove(id).expect("count checked above"));
    }
    let mut library_ids: Vec<i32> = Vec::with_capacity(ordered.len());
    for movie in &ordered {
        let library_id = ensure_root_folder_access(
            &state,
            &caller,
            Permission::LibraryEdit,
            movie.model.root_folder_id,
        )
        .await?;
        if let Some(profile_id) = body.quality_profile_id
            && !movie
                .profiles
                .iter()
                .any(|link| link.quality_profile_id == profile_id)
            && !caller.allows_in_library(Permission::LibraryAdd, library_id)
        {
            return Err(Problem::not_found());
        }
        library_ids.push(library_id);
    }
    let before: Vec<Movie> = ordered.iter().cloned().map(Movie::from).collect();
    let updated_stored = db::movies::bulk_update(
        &state.db,
        &ids,
        &db::movies::BulkPatch {
            monitored: body.monitored,
            minimum_availability: body.minimum_availability.clone(),
            tags: body.tags.clone(),
            add_tags,
            remove_tags,
            quality_profile_id: body.quality_profile_id,
            keep_primary_profile: false,
        },
    )
    .await
    .map_err(movie_error)?;
    let primary = |movie: &Movie| movie.profiles.first().map(|p| p.id);
    let actor = Actor::of(&state, &caller).await;
    let mut updated: Vec<Movie> = Vec::with_capacity(updated_stored.len());
    for (index, stored) in updated_stored.into_iter().enumerate() {
        let after = Movie::from(stored);
        let changes = Changes::new()
            .field("monitored", before[index].monitored, after.monitored)
            .field(
                "minimumAvailability",
                &before[index].minimum_availability,
                &after.minimum_availability,
            )
            .field("tags", &before[index].tags, &after.tags);
        let changes = if body.quality_profile_id.is_some() {
            changes.field("primaryProfileId", primary(&before[index]), primary(&after))
        } else {
            changes
        };
        let event = Event::new("movie.updated")
            .target("movie", after.id)
            .data(changes.into_data());
        record(&state, &actor, &ip, event).await;
        state.publish_movie_changed_in_library(after.id, library_ids[index]);
        updated.push(after);
    }
    Ok(Json(updated))
}

pub(crate) async fn root_path(state: &AppState, movie: &movies::Model) -> Result<String, Problem> {
    Ok(db::root_folders::find(&state.db, movie.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("movie without root folder"))?
        .path)
}

/// Removes a movie from the library. With `deleteFiles=true` the movie's
/// folder is deleted from disk too; by default the folder stays untouched.
/// With `addImportExclusion=true` the movie joins the import exclusion
/// list, so no add path re-adds it until the entry is removed.
#[utoipa::path(
    delete,
    path = "/api/v1/movies/{id}",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id"), DeleteParams),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
        (status = 409, description = "The movie has active downloads (`active_downloads`)", body = Problem),
    )
)]
pub async fn delete_movie(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Query(params): Query<DeleteParams>,
) -> Result<StatusCode, Problem> {
    delete_movie_now(
        &state,
        &caller,
        &ip,
        id,
        params.delete_files.unwrap_or(false),
        params.add_import_exclusion.unwrap_or(false),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes one movie with the options of [`delete_movie`], for the single
/// route and each movie of a bulk delete.
async fn delete_movie_now(
    state: &AppState,
    caller: &Caller,
    ip: &ClientIp,
    id: i32,
    delete_files: bool,
    add_import_exclusion: bool,
) -> Result<(), Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::movie_title_lock_key(id))
        .await;
    let movie = load(state, id).await?.model;
    let library_id = ensure_root_folder_access(
        state,
        caller,
        Permission::LibraryDelete,
        movie.root_folder_id,
    )
    .await?;
    let active = db::downloads::list_active_for_movie(&state.db, id)
        .await
        .map_err(failed)?;
    if !active.is_empty() {
        return Err(crate::downloads::active_downloads_problem("movie", &active));
    }
    let _folder_guard = if delete_files {
        Some(
            state
                .grabs
                .acquire_folder(movie.root_folder_id, &movie.folder_name)
                .await,
        )
    } else {
        None
    };
    let mut partial: Option<PartialDelete> = None;
    if delete_files {
        let root = root_path(state, &movie).await?;
        let dir = movie_dir(&root, &movie.folder_name)
            .ok_or_else(|| failed(format!("unsafe folder name {:?}", movie.folder_name)))?;
        if folder_parent_has_symlink(&root, &movie.folder_name) {
            tracing::error!(
                movie_id = id,
                folder = %movie.folder_name,
                "movie delete refused: folder passes through a symlinked folder"
            );
            return Err(failed(format!(
                "movie folder {:?} passes through a symlinked folder",
                movie.folder_name
            )));
        }
        let shared = db::movies::folder_holds_other(
            &state.db,
            movie.root_folder_id,
            &movie.folder_name,
            Some(movie.id),
        )
        .await
        .map_err(failed)?;
        if shared {
            tracing::info!(
                movie_id = id,
                folder = %movie.folder_name,
                "movie folder holds another title; keeping it on disk"
            );
        }
        let outside = outside_movie_files_to_discard(
            state,
            &root,
            movie.root_folder_id,
            Some(&dir),
            movie.id,
        )
        .await?;
        let root_ids: std::collections::BTreeSet<i32> =
            outside.iter().map(|file| file.root_folder_id).collect();
        for folder_id in root_ids {
            if folder_id != movie.root_folder_id {
                ensure_root_folder_access(state, caller, Permission::LibraryDelete, folder_id)
                    .await?;
            }
        }
        if !shared {
            crate::recycle_bin::ensure_root_for_source(&root, &dir).await?;
        }
        for file in &outside {
            crate::recycle_bin::ensure_root_for_source(&file.root, &file.path).await?;
        }
        for file in &outside {
            if let Some(subtitles) = &file.subtitles {
                subtitles.ensure_delete_roots(state, caller).await?;
            }
        }
        let folder_was_present = !shared && std::fs::symlink_metadata(&dir).is_ok();
        if !shared {
            crate::recycle_bin::discard_in_root(state, &root, dir.clone(), &movie.folder_name)
                .await?;
        }
        for file in outside {
            let prune_path = file.path.clone();
            if let Err(problem) = crate::recycle_bin::discard_in_root(
                state,
                &file.root,
                file.path,
                &file.relative_path,
            )
            .await
            {
                tracing::error!(
                    movie_id = id,
                    path = %prune_path.display(),
                    code = %problem.code,
                    detail = ?problem.detail,
                    "movie delete stopped after discarding some files"
                );
                let folder = PartialDelete {
                    root: root.clone(),
                    dir: dir.clone(),
                    folder_discarded: !shared,
                    folder_was_present,
                    library_id,
                };
                return Err(reconcile_partial_delete(state, &movie, &folder, problem).await);
            }
            if let Some(subtitles) = file.subtitles
                && let Err(error) = subtitles.execute().await
            {
                tracing::warn!(
                    movie_id = id,
                    path = %file.relative_path,
                    %error,
                    "could not discard an outside movie file's subtitles"
                );
            }
            prune_empty_parents(&prune_path, FsPath::new(&file.root));
        }
        partial = Some(PartialDelete {
            root,
            dir,
            folder_discarded: !shared,
            folder_was_present,
            library_id,
        });
    }
    let txn = match db::begin_immediate(&state.db).await {
        Ok(txn) => txn,
        Err(error) => {
            let problem = failed(error);
            let problem = reconcile_after_discards(state, &movie, &partial, problem).await;
            return Err(problem);
        }
    };
    let deleted: Result<(), Problem> = async {
        let active = match db::downloads::list_active_for_movie(&txn, id).await {
            Ok(active) => active,
            Err(error) => return Err(failed(error)),
        };
        if !active.is_empty() {
            return Err(crate::downloads::active_downloads_problem("movie", &active));
        }
        db::movies::delete(&txn, id).await.map_err(movie_error)?;
        if add_import_exclusion {
            db::import_exclusions::exclude_movie(&txn, movie.tmdb_id, &movie.title)
                .await
                .map_err(failed)?;
        }
        Ok(())
    }
    .await;
    match deleted {
        Ok(()) => {
            if let Err(error) = txn.commit().await {
                let problem = failed(error);
                let problem = reconcile_after_discards(state, &movie, &partial, problem).await;
                return Err(problem);
            }
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, movie_id = id, "movie delete rollback failed");
            }
            let problem = reconcile_after_discards(state, &movie, &partial, problem).await;
            return Err(problem);
        }
    }
    let event = Event::new("movie.deleted")
        .target("movie", id)
        .data(json!({ "title": movie.title, "deleteFiles": delete_files, "addImportExclusion": add_import_exclusion }));
    record(state, &Actor::of(state, caller).await, ip, event).await;
    state.publish_movie_changed_in_library(id, library_id);
    Ok(())
}

/// A bulk delete request for movies or shows.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkDeleteRequest {
    /// Ids of the titles to delete. Duplicates are ignored.
    pub(crate) ids: Vec<i32>,
    /// Also delete each title's folder on disk. Default `false`.
    #[serde(default)]
    pub(crate) delete_files: bool,
    /// Put each deleted title on the import exclusion list. Default `false`.
    #[serde(default)]
    pub(crate) add_import_exclusion: bool,
}

/// One title deleted by a bulk delete.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkDeleted {
    id: i32,
    title: String,
}

/// One title left in the library by a bulk delete, with the reason.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkDeleteRefused {
    id: i32,
    title: String,
    /// Stable problem code, for example `active_downloads`.
    code: String,
    /// Problem detail or title. An active downloads problem names each
    /// release and its state.
    message: String,
}

/// What a bulk delete removed and what it refused.
#[derive(Default, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkDeleteResult {
    /// The deleted titles, in the order of `ids`.
    deleted: Vec<BulkDeleted>,
    /// The titles left in the library, in the order of `ids`.
    refused: Vec<BulkDeleteRefused>,
}

impl BulkDeleteResult {
    pub(crate) fn push_deleted(&mut self, id: i32, title: String) {
        self.deleted.push(BulkDeleted { id, title });
    }

    pub(crate) fn push_refused(&mut self, id: i32, title: String, problem: Problem) {
        let message = match problem.detail {
            Some(detail) if !detail.is_empty() => detail,
            _ => problem.title,
        };
        self.refused.push(BulkDeleteRefused {
            id,
            title,
            code: problem.code,
            message,
        });
    }
}

/// Checks a bulk delete's ids and drops duplicates, keeping order.
pub(crate) fn checked_bulk_delete_ids(ids: &[i32], kind: &str) -> Result<Vec<i32>, Problem> {
    let mut unique: Vec<i32> = Vec::with_capacity(ids.len());
    for id in ids {
        if *id <= 0 {
            return Err(Problem::validation(
                "ids",
                &format!("must be positive {kind} ids"),
            ));
        }
        if !unique.contains(id) {
            unique.push(*id);
        }
    }
    if unique.is_empty() {
        return Err(Problem::validation(
            "ids",
            &format!("must hold at least one {kind} id"),
        ));
    }
    Ok(unique)
}

/// Checks every root folder a movie delete with files would touch: the movie
/// root, outside movie files and their subtitles.
async fn check_movie_delete_files_scope(
    state: &AppState,
    caller: &Caller,
    movie: &db::entities::movies::Model,
) -> Result<(), Problem> {
    let root = root_path(state, movie).await?;
    let dir = movie_dir(&root, &movie.folder_name)
        .ok_or_else(|| failed(format!("unsafe folder name {:?}", movie.folder_name)))?;
    let outside =
        outside_movie_files_to_discard(state, &root, movie.root_folder_id, Some(&dir), movie.id)
            .await?;
    let root_ids: std::collections::BTreeSet<i32> =
        outside.iter().map(|file| file.root_folder_id).collect();
    for folder_id in root_ids {
        if folder_id != movie.root_folder_id {
            ensure_root_folder_access(state, caller, Permission::LibraryDelete, folder_id).await?;
        }
    }
    for file in &outside {
        if let Some(subtitles) = &file.subtitles {
            subtitles.ensure_delete_roots(state, caller).await?;
        }
    }
    Ok(())
}

/// Deletes many movies at once, with the options of the single delete.
/// Every id must name a movie in a library where the caller may delete;
/// one missing or out-of-scope id refuses the whole request and changes
/// nothing. The movies are deleted one by one, so a movie with active
/// downloads is refused and named in the result while the others are
/// deleted; a movie deleted or moved to another library during the run is
/// refused and named too. Each deleted movie records a `movie.deleted` audit
/// event and publishes a change event.
#[utoipa::path(
    post,
    path = "/api/v1/movies/bulk-delete",
    tag = "movies",
    request_body = BulkDeleteRequest,
    responses(
        (status = 200, description = "The deleted movies and the movies that were refused", body = BulkDeleteResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie, or a movie outside the caller's libraries", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn bulk_delete_movies(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<BulkDeleteRequest>,
) -> Result<Json<BulkDeleteResult>, Problem> {
    let ids = checked_bulk_delete_ids(&body.ids, "movie")?;
    let stored = db::movies::find_by_ids(&state.db, &ids)
        .await
        .map_err(failed)?;
    if stored.len() != ids.len() {
        return Err(Problem::not_found());
    }
    let mut by_id: std::collections::HashMap<i32, Stored> = stored
        .into_iter()
        .map(|movie| (movie.model.id, movie))
        .collect();
    let mut targets: Vec<(i32, String)> = Vec::with_capacity(ids.len());
    for id in &ids {
        let movie = by_id.remove(id).ok_or_else(Problem::not_found)?;
        ensure_root_folder_access(
            &state,
            &caller,
            Permission::LibraryDelete,
            movie.model.root_folder_id,
        )
        .await?;
        if body.delete_files {
            check_movie_delete_files_scope(&state, &caller, &movie.model).await?;
        }
        targets.push((*id, movie.model.title));
    }
    let mut result = BulkDeleteResult::default();
    for (id, title) in targets {
        match delete_movie_now(
            &state,
            &caller,
            &ip,
            id,
            body.delete_files,
            body.add_import_exclusion,
        )
        .await
        {
            Ok(()) => result.push_deleted(id, title),
            Err(problem) => result.push_refused(id, title, problem),
        }
    }
    Ok(Json(result))
}

/// Where a movie delete with files stopped and what it may need to reconcile.
struct PartialDelete {
    root: String,
    dir: PathBuf,
    folder_discarded: bool,
    folder_was_present: bool,
    library_id: i32,
}

async fn reconcile_after_discards(
    state: &AppState,
    movie: &movies::Model,
    partial: &Option<PartialDelete>,
    problem: Problem,
) -> Problem {
    match partial {
        Some(partial) => reconcile_partial_delete(state, movie, partial, problem).await,
        None => problem,
    }
}

fn detail_paths(paths: &[String]) -> String {
    if paths.is_empty() {
        return "none".to_owned();
    }
    paths
        .iter()
        .map(|path| format!("\"{path}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_problem_detail(mut problem: Problem, note: &str) -> Problem {
    let detail = match problem.detail.take() {
        Some(existing) if !existing.is_empty() => format!("{existing} {note}"),
        _ => note.to_owned(),
    };
    problem.detail = Some(detail);
    problem
}

fn reconcile_could_not_update(
    problem: Problem,
    folder_name: &str,
    folder_removed: bool,
    removed_files: &[String],
) -> Problem {
    let mut removed = Vec::new();
    if folder_removed {
        removed.push(folder_name.to_owned());
    }
    removed.extend(removed_files.iter().cloned());
    let note = if removed.is_empty() {
        "Files were removed from disk, but the stored file rows could not be updated. \
         Retry the delete after checking the database."
            .to_owned()
    } else {
        format!(
            "Some files were already removed: {}. The stored file rows could not be \
             updated; retry the delete after checking the database.",
            detail_paths(&removed)
        )
    };
    append_problem_detail(problem, &note)
}

async fn delete_gone_movie_files(state: &AppState, gone: &[(i32, String)]) -> Result<(), String> {
    let txn = db::begin_immediate(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    for (file_id, _) in gone {
        if let Err(error) = db::movies::delete_file(&txn, *file_id).await {
            if let Err(rollback) = txn.rollback().await {
                tracing::error!(
                    %rollback,
                    "partial movie delete: could not roll back stored file row deletes"
                );
            }
            return Err(error.to_string());
        }
    }
    txn.commit().await.map_err(|error| error.to_string())
}

/// Drops the stored file rows of a movie whose files are gone from disk after
/// a delete stopped partway, and returns the original problem with a detail
/// reporting what was removed, what was kept and what could not be verified.
async fn reconcile_partial_delete(
    state: &AppState,
    movie: &movies::Model,
    partial: &PartialDelete,
    problem: Problem,
) -> Problem {
    let folder_removed = partial.folder_discarded
        && partial.folder_was_present
        && matches!(
            std::fs::symlink_metadata(&partial.dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        );
    let files = match db::movies::files_of(&state.db, movie.id).await {
        Ok(files) => files,
        Err(error) => {
            tracing::error!(
                movie_id = movie.id,
                %error,
                "partial movie delete: could not read the stored files"
            );
            return reconcile_could_not_update(problem, &movie.folder_name, folder_removed, &[]);
        }
    };
    let roots = match db::root_folders::list(&state.db).await {
        Ok(roots) => roots,
        Err(error) => {
            tracing::error!(
                movie_id = movie.id,
                %error,
                "partial movie delete: could not read the root folders"
            );
            return reconcile_could_not_update(problem, &movie.folder_name, folder_removed, &[]);
        }
    };
    let root = partial.root.clone();
    let dir = partial.dir.clone();
    let library_id = partial.library_id;
    let root_folder_id = movie.root_folder_id;
    let classified = tokio::task::spawn_blocking(move || {
        let mut gone = Vec::new();
        let mut kept = Vec::new();
        let mut unverified = Vec::new();
        for file in files {
            let Some(resolved) = resolve_stored_movie_file(
                &roots,
                &root,
                root_folder_id,
                Some(&dir),
                &file.relative_path,
            ) else {
                kept.push(file.relative_path);
                continue;
            };
            match std::fs::symlink_metadata(&resolved.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let inside_removed_folder = folder_removed && resolved.folder_dir.is_some();
                    if inside_removed_folder
                        || crate::recycle_bin::check_root_for_source_on_disk(
                            FsPath::new(&resolved.root),
                            &resolved.path,
                        )
                        .is_ok()
                    {
                        gone.push((file.id, file.relative_path));
                    } else {
                        unverified.push(file.relative_path);
                    }
                }
                _ => kept.push(file.relative_path),
            }
        }
        (gone, kept, unverified)
    })
    .await;
    let (gone, kept, unverified) = match classified {
        Ok(classified) => classified,
        Err(error) => {
            tracing::error!(
                movie_id = movie.id,
                %error,
                "partial movie delete: could not check the stored files on disk"
            );
            return reconcile_could_not_update(problem, &movie.folder_name, folder_removed, &[]);
        }
    };
    if !gone.is_empty() {
        if let Err(error) = delete_gone_movie_files(state, &gone).await {
            tracing::error!(
                movie_id = movie.id,
                %error,
                "partial movie delete: could not drop the stored file rows"
            );
            let gone_paths: Vec<String> = gone.iter().map(|(_, path)| path.clone()).collect();
            return reconcile_could_not_update(
                problem,
                &movie.folder_name,
                folder_removed,
                &gone_paths,
            );
        }
        state.publish_movie_changed_in_library(movie.id, library_id);
    }
    let mut removed = Vec::new();
    if folder_removed {
        removed.push(movie.folder_name.clone());
    }
    removed.extend(gone.iter().map(|(_, path)| path.clone()));
    let mut parts = Vec::new();
    if !removed.is_empty() {
        parts.push(format!(
            "Some files were already removed: {}.",
            detail_paths(&removed)
        ));
    }
    if !kept.is_empty() {
        parts.push(format!("Not removed: {}.", detail_paths(&kept)));
    }
    if !unverified.is_empty() {
        parts.push(format!(
            "Not verified because a root folder is unavailable: {}.",
            detail_paths(&unverified)
        ));
        parts.push(
            "The movie stays in the library and the unverified stored files were kept.".to_owned(),
        );
    } else {
        parts.push(
            "The movie stays in the library and its stored files now match the disk.".to_owned(),
        );
    }
    append_problem_detail(problem, &parts.join(" "))
}

/// Attaches one more quality profile to a movie. It is not primary.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/profiles",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id")),
    request_body = NewMovieProfile,
    responses(
        (status = 201, description = "The movie with the new profile", body = Movie),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
        (status = 409, description = "The movie has this profile already", body = Problem),
        (status = 422, description = "No such quality profile", body = Problem),
    )
)]
pub async fn add_profile(
    caller: Require<LibraryAdd>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<NewMovieProfile>,
) -> Result<(StatusCode, Json<Movie>), Problem> {
    let movie = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryAdd,
        movie.model.root_folder_id,
    )
    .await?;
    check_profile(&state, body.quality_profile_id, "qualityProfileId").await?;
    let updated = db::movies::add_profile(&state.db, id, body.quality_profile_id)
        .await
        .map_err(movie_error)?;
    let event = Event::new("movie.profile_added")
        .target("movie", id)
        .data(json!({ "qualityProfileId": body.quality_profile_id }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_movie_changed_in_library(id, library_id);
    Ok((StatusCode::CREATED, Json(updated.into())))
}

/// Makes one attached profile the primary profile of a movie. The profile
/// that was primary stays attached. Naming the profile that is already
/// primary returns the movie unchanged in its profiles.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/profiles/{pid}/primary",
    tag = "movies",
    params(
        ("id" = i32, Path, description = "Movie id"),
        ("pid" = i32, Path, description = "Profile attachment id (`profiles[].id`)"),
    ),
    responses(
        (status = 200, description = "The movie with the new primary profile", body = Movie),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
        (status = 422, description = "The profile is not a profile of this movie", body = Problem),
    )
)]
pub async fn make_primary_profile(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, pid)): Path<(i32, i32)>,
) -> Result<Json<Movie>, Problem> {
    let before = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        before.model.root_folder_id,
    )
    .await?;
    let previous_primary = before.profiles.first().map(|profile| profile.id);
    let updated = db::movies::set_primary_profile(&state.db, id, pid)
        .await
        .map_err(movie_error)?;
    if updated.profiles.first().map(|profile| profile.id) != previous_primary {
        let event = Event::new("movie.primary_profile_changed")
            .target("movie", id)
            .data(json!({
                "movieProfileId": pid,
                "previousPrimaryProfileId": previous_primary,
            }));
        record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
        state.publish_movie_changed_in_library(id, library_id);
    }
    Ok(Json(updated.into()))
}

/// Detaches a quality profile. Its file stays as an unmanaged file. The
/// primary profile cannot be removed while another exists. Refused with 409
/// `active_downloads` while a download outside the final states references
/// the profile; finished download rows keep their history.
#[utoipa::path(
    delete,
    path = "/api/v1/movies/{id}/profiles/{pid}",
    tag = "movies",
    params(
        ("id" = i32, Path, description = "Movie id"),
        ("pid" = i32, Path, description = "Profile attachment id (`profiles[].id`)"),
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie or profile", body = Problem),
        (status = 409, description = "The profile is primary (`primary_profile`), the last one (`last_profile`), or has active downloads (`active_downloads`)", body = Problem),
    )
)]
pub async fn remove_profile(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, pid)): Path<(i32, i32)>,
) -> Result<StatusCode, Problem> {
    let movie = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryDelete,
        movie.model.root_folder_id,
    )
    .await?;
    db::movies::remove_profile(&state.db, id, pid)
        .await
        .map_err(movie_error)?;
    let event = Event::new("movie.profile_removed")
        .target("movie", id)
        .data(json!({ "movieProfileId": pid }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_movie_changed_in_library(id, library_id);
    Ok(StatusCode::NO_CONTENT)
}

/// The files of a movie, managed and unmanaged.
#[utoipa::path(
    get,
    path = "/api/v1/movies/{id}/files",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id")),
    responses(
        (status = 200, description = "The files", body = Vec<MovieFile>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
    )
)]
pub async fn list_files(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<Vec<MovieFile>>, Problem> {
    let movie = load(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryRead,
        movie.model.root_folder_id,
    )
    .await?;
    let files = db::movies::files_of(&state.db, id).await.map_err(failed)?;
    Ok(Json(files.into_iter().map(MovieFile::from).collect()))
}

/// Deletes a file of a movie from disk and from the library. Its subtitle
/// files are discarded and a `deleted` history row is recorded.
#[utoipa::path(
    delete,
    path = "/api/v1/movies/{id}/files/{fid}",
    tag = "movies",
    params(
        ("id" = i32, Path, description = "Movie id"),
        ("fid" = i32, Path, description = "File id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie or file", body = Problem),
        (status = 409, description = "The file is outside the library folders (`file_outside_library`)", body = Problem),
    )
)]
pub async fn delete_file(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, fid)): Path<(i32, i32)>,
) -> Result<StatusCode, Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::movie_title_lock_key(id))
        .await;
    let stored = load(&state, id).await?;
    let movie = &stored.model;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryDelete,
        movie.root_folder_id,
    )
    .await?;
    let file = db::movies::find_file(&state.db, id, fid)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let quality_profile_id = match file.movie_profile_id {
        Some(link) => db::movies::link_quality_profile_id(&state.db, link)
            .await
            .map_err(failed)?,
        None => None,
    };
    delete_movie_file(&state, &caller, movie, &file, quality_profile_id).await?;
    let event = Event::new("movie.file_deleted")
        .target("movie", id)
        .data(json!({ "relativePath": file.relative_path }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_movie_changed_in_library(id, library_id);
    Ok(StatusCode::NO_CONTENT)
}

/// A stored movie file resolved and checked for deletion, before anything on
/// disk or in the database changes.
pub(crate) struct PreparedMovieFileDelete {
    pub(crate) file_id: i32,
    pub(crate) relative_path: String,
    quality_id: i32,
    resolved: ResolvedStoredFile,
    subtitles: crate::subtitles::SubtitleDiscard,
}

/// Resolves a stored movie file and checks its roots, the caller's permission
/// and its subtitles without deleting anything. Call
/// [`execute_movie_file_delete`] afterwards, or preflight every file of a
/// partial delete first and execute only when all passed.
pub(crate) async fn prepare_movie_file_delete(
    state: &AppState,
    caller: &crate::access::Caller,
    movie: &movies::Model,
    file: &movie_files::Model,
) -> Result<PreparedMovieFileDelete, Problem> {
    let root = root_path(state, movie).await?;
    let dir = movie_dir(&root, &movie.folder_name);
    let roots = db::root_folders::list(&state.db).await.map_err(failed)?;
    let resolve_roots = roots.clone();
    let resolve_root = root.clone();
    let resolve_dir = dir.clone();
    let resolve_relative = file.relative_path.clone();
    let movie_root_folder_id = movie.root_folder_id;
    let resolved = tokio::task::spawn_blocking(move || {
        resolve_stored_movie_file(
            &resolve_roots,
            &resolve_root,
            movie_root_folder_id,
            resolve_dir.as_deref(),
            &resolve_relative,
        )
    })
    .await
    .map_err(|error| failed(error.to_string()))?
    .ok_or_else(|| file_outside_library(&file.relative_path))?;
    if resolved.root_folder_id != movie.root_folder_id {
        ensure_root_folder_access(
            state,
            caller,
            Permission::LibraryDelete,
            resolved.root_folder_id,
        )
        .await?;
    }
    crate::recycle_bin::ensure_root_for_source(&resolved.root, &resolved.path).await?;
    let subtitles = crate::subtitles::SubtitleDiscard::prepare_stored(
        &state.db,
        &roots,
        &root,
        movie.root_folder_id,
        dir.as_deref(),
        crate::subtitles::VideoFile {
            target: db::subtitles::Target::MovieFile(file.id),
            relative_path: &file.relative_path,
            added_at: &file.added_at,
        },
        crate::subtitles::HistoryOwner::Movie(movie.id),
        &[],
        crate::subtitles::DiscardTarget::State(state),
    )
    .await
    .map_err(|error| match error {
        crate::subtitles::DiscardSubtitlesError::Discard(error) => {
            crate::recycle_bin::discard_failed(error)
        }
        error => failed(error),
    })?;
    subtitles.ensure_delete_roots(state, caller).await?;
    Ok(PreparedMovieFileDelete {
        file_id: file.id,
        relative_path: file.relative_path.clone(),
        quality_id: file.quality_id,
        resolved,
        subtitles,
    })
}

/// Discards a prepared movie file from disk and the library and records its
/// deleted history row. On failure after the video left the disk, the stored
/// row stays so the delete can be retried.
pub(crate) async fn execute_movie_file_delete(
    state: &AppState,
    movie: &movies::Model,
    prepared: PreparedMovieFileDelete,
    quality_profile_id: Option<i32>,
) -> Result<(), Problem> {
    let PreparedMovieFileDelete {
        file_id,
        relative_path,
        quality_id,
        resolved,
        subtitles,
    } = prepared;
    let prune_path = resolved.path.clone();
    crate::recycle_bin::discard_in_root(state, &resolved.root, resolved.path, &relative_path)
        .await?;
    subtitles
        .execute()
        .await
        .map_err(crate::subtitles::subtitle_discard_failed)?;
    let prune_base = resolved
        .folder_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(&resolved.root));
    prune_empty_parents(&prune_path, &prune_base);
    let deleted = db::movies::delete_file(&state.db, file_id)
        .await
        .map_err(failed)?;
    if !deleted {
        return Err(Problem::not_found());
    }
    let mut history = json!({
        "fileId": file_id,
        "relativePath": relative_path,
        "qualityId": quality_id,
    });
    if let Some(profile_id) = quality_profile_id {
        history["qualityProfileId"] = json!(profile_id);
    }
    if let Err(error) =
        db::history::record_file_deleted(&state.db, movie.id, history.to_string()).await
    {
        tracing::warn!(movie_id = movie.id, file = file_id, %error, "could not record the file delete in history");
    }
    Ok(())
}

/// Discards one stored movie file from disk and from the library, then
/// records its deleted history row. The caller has already checked access
/// to the movie's root folder.
pub(crate) async fn delete_movie_file(
    state: &AppState,
    caller: &crate::access::Caller,
    movie: &movies::Model,
    file: &movie_files::Model,
    quality_profile_id: Option<i32>,
) -> Result<(), Problem> {
    let prepared = prepare_movie_file_delete(state, caller, movie, file).await?;
    execute_movie_file_delete(state, movie, prepared, quality_profile_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_subtitle_discard_keeps_the_movie_file_rows() {
        use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
        use db::entities::{movie_files, movies};
        use unseenarr_core::permission::EffectivePermissions;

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
        let movie = movies::ActiveModel {
            tmdb_id: Set(1),
            title: Set("The Matrix".into()),
            sort_title: Set("matrix".into()),
            year: Set(1999),
            status: Set("released".into()),
            root_folder_id: Set(root.id),
            folder_name: Set("The Matrix (1999)".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        let folder = media.path().join(&movie.folder_name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Matrix.mkv"), b"video").unwrap();
        std::fs::write(folder.join("Matrix.en.srt"), b"subtitle").unwrap();
        let file = movie_files::ActiveModel {
            movie_id: Set(movie.id),
            relative_path: Set("Matrix.mkv".into()),
            size: Set(5),
            quality_id: Set(7),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        db::subtitles::record_external(
            &state.db,
            db::subtitles::Target::MovieFile(file.id),
            &[db::subtitles::Found {
                language: "en".into(),
                kind: unseenarr_core::subtitle::Kind::Normal,
                relative_path: "Matrix.en.srt".into(),
            }],
        )
        .await
        .unwrap();
        let caller = crate::access::Caller::new(
            "tester",
            EffectivePermissions::new(false, ["library:delete"]),
            None,
            None,
        );
        crate::subtitles::fail_next_subtitle_discard();
        let problem = delete_file(
            Require::<LibraryDelete>::for_test(caller),
            State(state.clone()),
            ClientIp::default(),
            Path((movie.id, file.id)),
        )
        .await
        .expect_err("the subtitle discard failure must surface");

        assert_eq!(problem.code, "recycle_bin_discard_failed");
        assert!(folder.join("Matrix.en.srt").exists(), "the subtitle stays");
        assert!(
            db::movies::find_file(&state.db, movie.id, file.id)
                .await
                .unwrap()
                .is_some(),
            "the movie file row stays"
        );
        assert_eq!(
            db::subtitles::of_file(&state.db, db::subtitles::Target::MovieFile(file.id))
                .await
                .unwrap()
                .len(),
            1,
            "the subtitle row stays trackable"
        );
    }

    #[test]
    fn only_a_relative_folder_path_stays_inside_the_root() {
        assert!(movie_dir("/m", "Dune (2021)").is_some());
        assert_eq!(
            movie_dir("/m", "The Matrix Collection/The Matrix (1999)"),
            Some(FsPath::new("/m").join("The Matrix Collection/The Matrix (1999)"))
        );
        for bad in ["", ".", "./Dune (2021)", "..", "../x", "a/../b", "/abs"] {
            assert!(movie_dir("/m", bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_a_relative_path_without_dots_stays_inside_the_folder() {
        let dir = FsPath::new("/m/Dune (2021)");
        assert!(movie_file_path(dir, "Dune.mkv").is_some());
        assert!(movie_file_path(dir, "extras/Dune.mkv").is_some());
        for bad in ["", "./x.mkv", "../x.mkv", "/etc/passwd", "a/../../b", ".."] {
            assert!(movie_file_path(dir, bad).is_none(), "{bad}");
        }
    }

    fn root_model(id: i32, path: &str, media_kind: &str) -> root_folders::Model {
        root_folders::Model {
            id,
            path: path.to_owned(),
            media_kind: media_kind.to_owned(),
            library_id: 1,
            created_at: "now".to_owned(),
        }
    }

    #[test]
    fn the_longest_movie_root_ignores_trailing_separators_and_other_kinds() {
        let roots = vec![
            root_model(1, "/movies/////", db::profiles::MOVIE),
            root_model(2, "/movies/4k", db::profiles::MOVIE),
            root_model(3, "/shows", db::profiles::SHOW),
        ];
        let (folder, rest) =
            longest_movie_root(&roots, "/movies/4k/The Matrix (1999)/uhd.mkv").unwrap();
        assert_eq!(folder.id, 2);
        assert_eq!(rest, "The Matrix (1999)/uhd.mkv");
        assert!(
            longest_movie_root(&roots, "/shows/The Matrix (1999)/uhd.mkv").is_none(),
            "a show root folder is not a movie root folder"
        );
    }

    #[test]
    fn windows_and_unc_movie_roots_match_case_insensitively() {
        let roots = vec![
            root_model(1, r"D:\Movies\", db::profiles::MOVIE),
            root_model(2, r"d:\movies\4K\", db::profiles::MOVIE),
            root_model(3, r"\\Server\Share\Movies", db::profiles::MOVIE),
        ];
        let (folder, rest) =
            longest_movie_root(&roots, r"d:\movies\4k\The Matrix (1999)\uhd.mkv").unwrap();
        assert_eq!(folder.id, 2);
        assert_eq!(rest, "The Matrix (1999)/uhd.mkv");
        let (folder, rest) =
            longest_movie_root(&roots, r"\\server\share\movies\The Matrix (1999)\uhd.mkv").unwrap();
        assert_eq!(folder.id, 3);
        assert_eq!(rest, "The Matrix (1999)/uhd.mkv");
    }

    #[test]
    fn sidecar_paths_resolve_under_the_movie_root_and_next_to_the_video() {
        let roots = vec![root_model(1, "/movies-4k", db::profiles::MOVIE)];
        let video = "/movies-4k/The Matrix (1999)/uhd.mkv";
        let expected = FsPath::new("/movies-4k")
            .join("The Matrix (1999)")
            .join("uhd.en.srt");
        let absolute = resolve_movie_sidecar(
            &roots,
            "/movies",
            0,
            None,
            video,
            "/movies-4k/The Matrix (1999)/uhd.en.srt",
        )
        .unwrap();
        assert_eq!(absolute.root_folder_id, 1);
        assert_eq!(absolute.path, expected);
        let root_relative = resolve_movie_sidecar(
            &roots,
            "/movies",
            0,
            None,
            video,
            "The Matrix (1999)/uhd.en.srt",
        )
        .unwrap();
        assert_eq!(root_relative.root_folder_id, 1);
        assert_eq!(root_relative.path, expected);
        let sibling =
            resolve_movie_sidecar(&roots, "/movies", 0, None, video, "uhd.en.srt").unwrap();
        assert_eq!(sibling.root_folder_id, 1);
        assert_eq!(sibling.path, expected);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_below_the_movie_folder_is_refused() {
        use std::os::unix::fs::symlink;

        let base = tempfile::tempdir().unwrap();
        let movie = base.path().join("movie");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(&movie).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, movie.join("escape")).unwrap();
        symlink(outside.join("video.mkv"), movie.join("linked.mkv")).unwrap();
        // The movie folder itself may be a symlink.
        symlink(&movie, base.path().join("movie-link")).unwrap();

        assert!(movie_file_path(&movie, "sub/video.mkv").is_some());
        assert!(movie_file_path(&movie, "escape/video.mkv").is_none());
        assert!(movie_file_path(&movie, "escape").is_none());
        assert!(movie_file_path(&movie, "linked.mkv").is_some());
        let linked_movie = base.path().join("movie-link");
        assert!(movie_file_path(&linked_movie, "sub/video.mkv").is_some());
        assert!(movie_file_path(&linked_movie, "escape/video.mkv").is_none());
        assert!(movie_file_path(&linked_movie, "linked.mkv").is_some());
    }
}
