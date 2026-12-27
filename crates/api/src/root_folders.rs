//! Root folders and the server-side folder browser (docs/09-filesystem.md).

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use db::entities::root_folders;
use db::root_folders::RootFolderError;
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::permission::Permission;
use unseenarr_core::root_folder::{self, Overlap};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Caller, LibraryEdit, Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RootFolder {
    pub(crate) id: i32,
    pub(crate) path: String,
    /// `movie` or `show`: the kind of items the folder holds.
    pub(crate) media_kind: String,
    pub(crate) library_id: i32,
    /// False when the folder is missing or cannot be read right now.
    pub(crate) accessible: bool,
    /// Bytes available to Unseenarr on the filesystem of the folder. Absent when
    /// the folder is not accessible.
    pub(crate) free_space: Option<u64>,
    /// Sub-folders on disk that no movie or show uses, sorted.
    pub(crate) unmapped_folders: Vec<String>,
    created_at: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewRootFolder {
    /// An absolute path on the server. It must exist, be a directory that
    /// Unseenarr can write to, and not lie inside or contain another root folder.
    path: String,
    /// Library to place this root folder in. Defaults to the default library.
    library_id: Option<i32>,
    /// `movie` or `show`. Defaults to `movie`.
    #[serde(default = "default_media_kind")]
    media_kind: String,
}

fn default_media_kind() -> String {
    db::profiles::MOVIE.to_owned()
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RootFolderPatch {
    library_id: i32,
}

/// A root folder offered as the target of a title move.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveTarget {
    pub(crate) id: i32,
    pub(crate) path: String,
    /// `movie` or `show`.
    pub(crate) media_kind: String,
    pub(crate) library_id: i32,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct MoveTargetsParams {
    /// `movie` (the default) or `show`.
    media_kind: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct BrowserFolder {
    name: String,
    path: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FolderListing {
    /// The listed folder. Empty for the top level (the drives on Windows).
    path: String,
    /// The folder above, `None` at the top level.
    parent: Option<String>,
    /// The sub-folders, by name.
    folders: Vec<BrowserFolder>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BrowseParams {
    /// Absolute path of the folder to list. Empty or absent lists the top level.
    path: Option<String>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "root folders");
    Problem::internal()
}

/// Refuses a root folder whose kind differs from `media_kind`, as a 422 on
/// `field`.
pub(crate) fn check_kind(
    root: &root_folders::Model,
    media_kind: &str,
    field: &str,
) -> Result<(), Problem> {
    if root.media_kind == media_kind {
        return Ok(());
    }
    Err(Problem::validation(
        field,
        &format!("must be the id of a {media_kind} root folder"),
    ))
}

fn root_folder_error(error: RootFolderError) -> Problem {
    match error {
        RootFolderError::NotFound => Problem::not_found(),
        RootFolderError::PathTaken => {
            Problem::conflict("path_taken", "This folder is already a root folder")
        }
        RootFolderError::InUse => Problem::conflict(
            "root_folder_in_use",
            "A movie or show lives in this root folder; remove them first",
        ),
        RootFolderError::InvalidKind => {
            Problem::validation("mediaKind", "must be `movie` or `show`")
        }
        RootFolderError::Db(error) => failed(error),
    }
}

/// Runs blocking disk access off the async workers.
async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Problem> {
    tokio::task::spawn_blocking(job).await.map_err(failed)
}

fn describe(model: root_folders::Model, known: &[String]) -> RootFolder {
    let path = Path::new(&model.path);
    let on_disk = list_dirs(path);
    // Windows reports a volume's free space even for a path that is gone, so
    // only ask when the folder is readable at all.
    let accessible = on_disk.is_ok();
    RootFolder {
        id: model.id,
        media_kind: model.media_kind,
        library_id: model.library_id,
        accessible,
        free_space: if accessible {
            fs4::available_space(path).ok()
        } else {
            None
        },
        unmapped_folders: root_folder::unmapped(
            on_disk
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name),
            known,
        ),
        path: model.path,
        created_at: model.created_at,
    }
}

/// The sub-directories of `path` as (name, full path), in disk order.
fn list_dirs(path: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    Ok(std::fs::read_dir(path)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect())
}

/// An absolute path without `.`, `..` and trailing separators.
fn clean(path: &str) -> Result<PathBuf, Problem> {
    let path = Path::new(path.trim());
    if !path.is_absolute() {
        return Err(Problem::validation("path", "must be an absolute path"));
    }
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(Problem::validation("path", "must not contain `..`"));
    }
    Ok(path.components().collect())
}

/// Checks that `path` is a directory Unseenarr can write to and returns its
/// canonical form, for comparison.
fn inspect(path: &Path) -> Result<PathBuf, &'static str> {
    let meta = std::fs::metadata(path).map_err(|error| match error.kind() {
        ErrorKind::NotFound => "does not exist",
        _ => "cannot be read",
    })?;
    if !meta.is_dir() {
        return Err("is not a directory");
    }
    let probe = path.join(format!(".unseenarr-write-test-{}", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
        .map_err(|_| "is not writable by Unseenarr")?;
    let _ = std::fs::remove_file(&probe);
    std::fs::canonicalize(path).map_err(|_| "cannot be read")
}

/// Loads every root folder visible to `caller` under `permission` from the
/// database and inspects it on disk off the async runtime.
pub(crate) async fn load_all_for_caller(
    state: &AppState,
    caller: &Caller,
    permission: Permission,
) -> Result<Vec<RootFolder>, String> {
    let mut folders = Vec::new();
    for model in db::root_folders::list(&state.db)
        .await
        .map_err(|error| error.to_string())?
    {
        if !caller.allows_in_library(permission, model.library_id) {
            continue;
        }
        let mut known = db::root_folders::movie_folder_names(&state.db, model.id)
            .await
            .map_err(|error| error.to_string())?;
        known.extend(
            db::root_folders::show_folder_names(&state.db, model.id)
                .await
                .map_err(|error| error.to_string())?,
        );
        folders.push((model, known));
    }
    tokio::task::spawn_blocking(move || {
        folders
            .into_iter()
            .map(|(model, known)| describe(model, &known))
            .collect()
    })
    .await
    .map_err(|error| error.to_string())
}

/// Every root folder visible to the caller, with its free space and unmapped
/// folders.
#[utoipa::path(
    get,
    path = "/api/v1/root-folders",
    tag = "root-folders",
    responses(
        (status = 200, description = "The root folders", body = Vec<RootFolder>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_root_folders(
    caller: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<RootFolder>>, Problem> {
    load_all_for_caller(&state, &caller, Permission::SettingsRead)
        .await
        .map_err(failed)
        .map(Json)
}

/// Root folders of one kind in the libraries where the caller holds
/// `library:edit`, for choosing a move target. No disk access.
#[utoipa::path(
    get,
    path = "/api/v1/root-folders/move-targets",
    tag = "root-folders",
    params(MoveTargetsParams),
    responses(
        (status = 200, description = "The root folders", body = Vec<MoveTarget>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list_move_targets(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    Query(params): Query<MoveTargetsParams>,
) -> Result<Json<Vec<MoveTarget>>, Problem> {
    let media_kind = params
        .media_kind
        .unwrap_or_else(|| db::profiles::MOVIE.to_owned());
    if !matches!(
        media_kind.as_str(),
        db::profiles::MOVIE | db::profiles::SHOW
    ) {
        return Err(Problem::validation(
            "mediaKind",
            "must be `movie` or `show`",
        ));
    }
    let folders = db::root_folders::list_for_kind(&state.db, &media_kind)
        .await
        .map_err(failed)?;
    Ok(Json(
        folders
            .into_iter()
            .filter(|folder| caller.allows_in_library(Permission::LibraryEdit, folder.library_id))
            .map(|folder| MoveTarget {
                id: folder.id,
                path: folder.path,
                media_kind: folder.media_kind,
                library_id: folder.library_id,
            })
            .collect(),
    ))
}

/// Adds a root folder after checking the path on disk.
#[utoipa::path(
    post,
    path = "/api/v1/root-folders",
    tag = "root-folders",
    request_body = NewRootFolder,
    responses(
        (status = 201, description = "The new root folder", body = RootFolder),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such library", body = Problem),
        (status = 409, description = "The folder is already a root folder", body = Problem),
        (status = 422, description = "The path is not usable", body = Problem),
    )
)]
pub async fn create_root_folder(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewRootFolder>,
) -> Result<(StatusCode, Json<RootFolder>), Problem> {
    if !matches!(
        body.media_kind.as_str(),
        db::profiles::MOVIE | db::profiles::SHOW
    ) {
        return Err(Problem::validation(
            "mediaKind",
            "must be `movie` or `show`",
        ));
    }
    let library_id = match body.library_id {
        Some(id) => {
            if !caller.allows_in_library(Permission::SettingsManage, id) {
                return Err(Problem::not_found());
            }
            if db::libraries::find(&state.db, id)
                .await
                .map_err(failed)?
                .is_none()
            {
                return Err(Problem::validation(
                    "libraryId",
                    "must be the id of a library",
                ));
            }
            id
        }
        None => {
            let id = db::libraries::default_id(&state.db)
                .await
                .map_err(failed)?
                .ok_or_else(|| Problem::validation("libraryId", "no library exists"))?;
            if !caller.allows_in_library(Permission::SettingsManage, id) {
                return Err(Problem::not_found());
            }
            id
        }
    };
    let path = clean(&body.path)?;
    let shown = path
        .to_str()
        .ok_or_else(|| Problem::validation("path", "must be valid text"))?
        .to_owned();
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let existing = db::root_folders::list(&txn).await.map_err(failed)?;
    let checked = {
        let path = path.clone();
        blocking(move || {
            let canonical = inspect(&path)?;
            // A stored folder that is gone is compared as written.
            let others: Vec<(PathBuf, String)> = existing
                .iter()
                .map(|other| {
                    let stored = PathBuf::from(&other.path);
                    (
                        std::fs::canonicalize(&stored).unwrap_or(stored),
                        other.path.clone(),
                    )
                })
                .collect();
            let clash = root_folder::overlap(
                &canonical,
                others.iter().map(|(canonical, _)| canonical.as_path()),
            )
            .map(|overlap| {
                let shown = |found: &Path| {
                    others
                        .iter()
                        .find(|(canonical, _)| canonical == found)
                        .map_or_else(String::new, |(_, stored)| stored.clone())
                };
                match overlap {
                    Overlap::Same(_) => Err(None),
                    Overlap::Inside(other) => {
                        Err(Some(format!("is inside the root folder {}", shown(other))))
                    }
                    Overlap::Contains(other) => {
                        Err(Some(format!("contains the root folder {}", shown(other))))
                    }
                }
            });
            Ok::<_, &'static str>(clash.unwrap_or(Ok(())))
        })
        .await?
    };
    match checked {
        Err(message) => return Err(Problem::validation("path", message)),
        Ok(Err(None)) => return Err(root_folder_error(RootFolderError::PathTaken)),
        Ok(Err(Some(message))) => return Err(Problem::validation("path", &message)),
        Ok(Ok(())) => {}
    }
    let created = db::root_folders::create_with_kind(&txn, shown, library_id, &body.media_kind)
        .await
        .map_err(root_folder_error)?;
    txn.commit().await.map_err(failed)?;
    let event = Event::new("root_folder.created")
        .target("root_folder", created.id)
        .data(json!({ "path": created.path, "libraryId": created.library_id, "mediaKind": created.media_kind }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    let described = blocking(move || describe(created, &[])).await?;
    Ok((StatusCode::CREATED, Json(described)))
}

/// Moves a root folder to another library.
#[utoipa::path(
    patch,
    path = "/api/v1/root-folders/{id}",
    tag = "root-folders",
    params(("id" = i32, Path, description = "Root folder id")),
    request_body = RootFolderPatch,
    responses(
        (status = 200, description = "The updated root folder", body = RootFolder),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such root folder or library", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_root_folder(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<RootFolderPatch>,
) -> Result<Json<RootFolder>, Problem> {
    let current = db::root_folders::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    if !caller.allows_in_library(Permission::SettingsManage, current.library_id)
        || !caller.allows_in_library(Permission::SettingsManage, body.library_id)
    {
        return Err(Problem::not_found());
    }
    if db::libraries::find(&state.db, body.library_id)
        .await
        .map_err(failed)?
        .is_none()
    {
        return Err(Problem::validation(
            "libraryId",
            "must be the id of a library",
        ));
    }
    let updated = db::root_folders::set_library(&state.db, id, body.library_id)
        .await
        .map_err(root_folder_error)?;
    let mut known = db::root_folders::movie_folder_names(&state.db, id)
        .await
        .map_err(failed)?;
    known.extend(
        db::root_folders::show_folder_names(&state.db, id)
            .await
            .map_err(failed)?,
    );
    let event = Event::new("root_folder.updated")
        .target("root_folder", id)
        .data(
            Changes::new()
                .field("libraryId", current.library_id, updated.library_id)
                .into_data(),
        );
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    let described = blocking(move || describe(updated, &known)).await?;
    Ok(Json(described))
}

/// Deletes a root folder that no movie or show uses. The folder on disk stays.
#[utoipa::path(
    delete,
    path = "/api/v1/root-folders/{id}",
    tag = "root-folders",
    params(("id" = i32, Path, description = "Root folder id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such root folder", body = Problem),
        (status = 409, description = "A movie or show lives in the root folder", body = Problem),
    )
)]
pub async fn delete_root_folder(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
) -> Result<StatusCode, Problem> {
    let current = db::root_folders::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    if !caller.allows_in_library(Permission::SettingsManage, current.library_id) {
        return Err(Problem::not_found());
    }
    db::root_folders::delete(&state.db, id)
        .await
        .map_err(root_folder_error)?;
    let event = Event::new("root_folder.deleted")
        .target("root_folder", id)
        .data(json!({ "path": current.path }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Lists the sub-folders of a folder on the server, for choosing a root
/// folder. Without a path it lists the top level.
#[utoipa::path(
    get,
    path = "/api/v1/filesystem",
    tag = "root-folders",
    params(BrowseParams),
    responses(
        (status = 200, description = "The sub-folders", body = FolderListing),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "The path cannot be listed", body = Problem),
    )
)]
pub async fn browse(
    _: Require<SettingsManage>,
    Query(params): Query<BrowseParams>,
) -> Result<Json<FolderListing>, Problem> {
    let requested = params.path.unwrap_or_default();
    let path = if requested.trim().is_empty() {
        None
    } else {
        Some(clean(&requested)?)
    };
    let listing =
        blocking(move || match path {
            None => Ok(top_level()),
            Some(path) => list_dirs(&path)
                .map(|dirs| listing(&path, dirs))
                .map_err(|error| match error.kind() {
                    ErrorKind::NotFound => "does not exist",
                    ErrorKind::NotADirectory => "is not a directory",
                    _ => "cannot be read",
                }),
        })
        .await?;
    listing
        .map(Json)
        .map_err(|message| Problem::validation("path", message))
}

fn listing(path: &Path, dirs: Vec<(String, PathBuf)>) -> FolderListing {
    let mut folders: Vec<BrowserFolder> = dirs
        .into_iter()
        .map(|(name, path)| BrowserFolder {
            name,
            path: path.to_string_lossy().into_owned(),
        })
        .collect();
    folders.sort_by_key(|folder| folder.name.to_lowercase());
    FolderListing {
        path: path.to_string_lossy().into_owned(),
        // Above the root of a Windows drive come the drives.
        parent: path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .or_else(|| cfg!(windows).then(String::new)),
        folders,
    }
}

/// `/` on Unix; the drives on Windows.
fn top_level() -> FolderListing {
    #[cfg(windows)]
    {
        let folders = ('A'..='Z')
            .map(|letter| format!("{letter}:\\"))
            .filter(|drive| Path::new(drive).is_dir())
            .map(|drive| BrowserFolder {
                name: drive.clone(),
                path: drive,
            })
            .collect();
        FolderListing {
            path: String::new(),
            parent: None,
            folders,
        }
    }
    #[cfg(not(windows))]
    {
        listing(
            Path::new("/"),
            list_dirs(Path::new("/")).unwrap_or_default(),
        )
    }
}
