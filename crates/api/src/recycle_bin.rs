//! The recycle bin (docs/09-filesystem.md): replaced and deleted files are
//! moved into a folder instead of being erased.
//!
//! Each discard lands in `<bin>/<UTC timestamp>/<relative path>`. The cleanup
//! task reads the timestamp back from the directory name, so the bin needs no
//! index and no database row.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use db::settings::{set_i64, set_string};
use sea_orm::DbErr;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// The folder discarded files go to. Empty means off.
pub const PATH_KEY: &str = "recycle_bin.path";
/// How long a discarded file is kept, in days.
pub const RETENTION_KEY: &str = "recycle_bin.retention_days";
/// Default retention, in days.
pub const DEFAULT_RETENTION_DAYS: i64 = 7;
/// Setting for the cleanup interval (`docs/10-configuration.md`).
pub const CLEANUP_INTERVAL_KEY: &str = "tasks.recycle_bin_cleanup_interval_hours";
/// Default cleanup interval, in hours.
pub const DEFAULT_CLEANUP_HOURS: i64 = 24;
/// The name of the cleanup task.
pub const CLEANUP_TASK: &str = "recycle_bin.cleanup";

const STAMP_FORMAT: &str = "%Y%m%dT%H%M%SZ";

/// A setting that could not be read from the database, keeping the database
/// error as its source.
#[derive(Debug)]
struct SettingReadError {
    context: &'static str,
    source: DbErr,
}

impl fmt::Display for SettingReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.source)
    }
}

impl std::error::Error for SettingReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Reads a setting, the environment override first. A database error is
/// returned instead of falling back to a default.
async fn text(state: &AppState, key: &str) -> Result<Option<String>, DbErr> {
    let value = match state.settings_overrides.get(key) {
        Some(raw) => Some(raw.expose().to_owned()),
        None => db::settings::get_string(&state.db, key).await?,
    };
    Ok(value.filter(|value| !value.trim().is_empty()))
}

async fn number(state: &AppState, key: &str, default: i64) -> Result<i64, DbErr> {
    let value = match state.settings_overrides.get(key) {
        Some(raw) => raw.expose().trim().parse::<i64>().ok(),
        None => db::settings::get_i64(&state.db, key).await?,
    };
    Ok(value.unwrap_or(default))
}

/// The configured recycle bin folder, or `None` when the bin is off. A
/// database read error fails instead of counting as off.
pub async fn path(state: &AppState) -> io::Result<Option<PathBuf>> {
    let Some(configured) = text(state, PATH_KEY).await.map_err(|error| {
        io::Error::other(SettingReadError {
            context: "could not read the recycle bin path",
            source: error,
        })
    })?
    else {
        return Ok(None);
    };
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(trimmed)))
}

/// The configured retention, in days.
pub async fn retention_days(state: &AppState) -> io::Result<i64> {
    number(state, RETENTION_KEY, DEFAULT_RETENTION_DAYS)
        .await
        .map(|days| days.max(0))
        .map_err(|error| {
            io::Error::other(SettingReadError {
                context: "could not read the recycle bin retention",
                source: error,
            })
        })
}

/// Removes a file or folder, counting an already missing path as removed.
fn remove(source: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(source) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(source),
        Ok(_) => std::fs::remove_file(source),
    }
}

/// Where the entry goes inside the bin, keeping only normal components so a
/// stored relative path cannot climb out of the bin folder.
fn relative_target(relative: &str, source: &Path) -> PathBuf {
    let mut target = PathBuf::new();
    for component in Path::new(relative).components() {
        if let Component::Normal(part) = component {
            target.push(part);
        }
    }
    if target.as_os_str().is_empty() {
        target = source
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("file"));
    }
    target
}

/// A reserved path in the recycle bin. Dropping it removes its timestamp
/// folder when nothing was committed to it.
pub(crate) struct BinReservation {
    target: PathBuf,
    stamp_dir: PathBuf,
    keep: bool,
}

impl BinReservation {
    pub(crate) fn target(&self) -> &Path {
        &self.target
    }

    pub(crate) fn commit(mut self) {
        self.keep = true;
    }
}

impl Drop for BinReservation {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        if let Err(error) = std::fs::remove_dir_all(&self.stamp_dir)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(
                path = %self.stamp_dir.display(),
                %error,
                "could not remove an empty recycle bin timestamp folder"
            );
        }
    }
}

/// The path a discarded or backed-up entry takes inside `bin`, creating its
/// timestamp folder and parent folders.
fn reserve_with(
    bin: &Path,
    source: &Path,
    relative: &str,
    now: DateTime<Utc>,
) -> io::Result<BinReservation> {
    std::fs::create_dir_all(bin)?;
    let stamp = now.format(STAMP_FORMAT).to_string();
    let mut stamp_dir = bin.join(&stamp);
    for number in 1u32.. {
        match std::fs::create_dir(&stamp_dir) {
            Ok(()) => break,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                stamp_dir = bin.join(format!("{stamp}-{number}"));
            }
            Err(error) => return Err(error),
        }
    }
    let target = stamp_dir.join(relative_target(relative, source));
    let reservation = BinReservation {
        target,
        stamp_dir,
        keep: false,
    };
    if let Some(parent) = reservation.target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(reservation)
}

/// Reserves a path for a copy of `source` inside `bin`, keeping `source` in
/// place. The caller hardlinks or copies the file into it.
pub(crate) fn reserve_in_bin(
    bin: &Path,
    source: &Path,
    relative: &str,
) -> io::Result<BinReservation> {
    reserve_with(bin, source, relative, Utc::now())
}

/// True when `source` is gone from disk. Other metadata failures still fail
/// the discard.
fn source_is_gone(source: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(source) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Whether a missing move source counts as discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MoveVerdict {
    Gone,
    SourceStillThere,
}

/// Moves `source` into `bin` under a timestamp directory. When the rename
/// is refused — the usual case when the bin is on another filesystem than
/// the library, a common Docker split — the entry is copied recursively
/// and the source removed after the copy, for folders as well as files.
/// A source that is already gone counts as discarded, checked before any
/// timestamp directory is created. Returns true when `source` was already
/// gone.
fn move_into_outcome(
    bin: &Path,
    source: &Path,
    relative: &str,
    now: DateTime<Utc>,
) -> io::Result<bool> {
    move_into_outcome_with(bin, source, relative, now, |from, to| {
        rename_or_copy(from, to, |from, to| std::fs::rename(from, to))
    })
}

fn move_into_outcome_with(
    bin: &Path,
    source: &Path,
    relative: &str,
    now: DateTime<Utc>,
    move_entry: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<bool> {
    if source_is_gone(source)? {
        return Ok(true);
    }
    let reservation = reserve_with(bin, source, relative, now)?;
    match move_entry(source, reservation.target()) {
        Ok(()) => {
            reservation.commit();
            Ok(false)
        }
        Err(error) => {
            if error
                .get_ref()
                .is_some_and(|inner| inner.is::<SourceRemovalFailed>())
            {
                reservation.commit();
            }
            Err(error)
        }
    }
}

/// Moves `source` into the bin, or removes it when the bin is off.
#[cfg(test)]
pub(crate) fn move_into(
    bin: &Path,
    source: &Path,
    relative: &str,
    now: DateTime<Utc>,
) -> io::Result<()> {
    move_into_outcome(bin, source, relative, now).map(|_| ())
}

/// Removes a partial target after a failed copy into the recycle bin and
/// logs when even that cleanup fails.
fn remove_failed_target(target: &Path) {
    if let Err(error) = remove(target) {
        tracing::warn!(
            path = %target.display(),
            %error,
            "could not remove a partial recycle bin target"
        );
    }
}

/// A move whose copy finished but whose source could not be removed. The
/// full copy stays in the bin at `target`.
#[derive(Debug)]
struct SourceRemovalFailed {
    source: PathBuf,
    target: PathBuf,
    error: io::Error,
}

impl fmt::Display for SourceRemovalFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "could not remove source {}; a full copy is kept in the recycle bin at {}: {}",
            self.source.display(),
            self.target.display(),
            self.error
        )
    }
}

impl std::error::Error for SourceRemovalFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Renames `source` to `target`, falling back to copy-then-remove when the
/// rename is refused. A failed copy removes the partial target and leaves
/// the source in place. When removing the source fails after a full copy,
/// the copy stays and the error names its path.
fn rename_or_copy(
    source: &Path,
    target: &Path,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    rename_or_copy_with(source, target, rename, remove)
}

fn rename_or_copy_with(
    source: &Path,
    target: &Path,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
    remove_source: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if rename(source, target).is_ok() {
        return Ok(());
    }
    if let Err(error) = copy_tree(source, target) {
        remove_failed_target(target);
        return Err(error);
    }
    if let Err(error) = remove_source(source) {
        return Err(io::Error::other(SourceRemovalFailed {
            source: source.to_path_buf(),
            target: target.to_path_buf(),
            error,
        }));
    }
    Ok(())
}

/// Creates the parent folder of `target` when `target` has one.
fn ensure_parent(target: &Path) -> io::Result<()> {
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// Recreates the symlink at `source` as a symlink at `target`, with the
/// same link target. The link itself is never followed.
#[cfg(unix)]
fn copy_symlink(source: &Path, target: &Path) -> io::Result<()> {
    ensure_parent(target)?;
    let link_target = std::fs::read_link(source)?;
    std::os::unix::fs::symlink(&link_target, target)
}

/// Recreates the symlink at `source` as a symlink at `target`, with the
/// same link target. The link itself is never followed. Windows needs to
/// know whether the link points at a file or a folder, so only this check
/// looks through the link. A link whose target is gone is made a file link.
#[cfg(windows)]
fn copy_symlink(source: &Path, target: &Path) -> io::Result<()> {
    ensure_parent(target)?;
    let link_target = std::fs::read_link(source)?;
    let is_dir = std::fs::metadata(source).is_ok_and(|meta| meta.is_dir());
    if is_dir {
        std::os::windows::fs::symlink_dir(&link_target, target)
    } else {
        std::os::windows::fs::symlink_file(&link_target, target)
    }
}

/// Recreates the symlink at `source` as a symlink at `target`.
#[cfg(not(any(unix, windows)))]
fn copy_symlink(source: &Path, _target: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "copying a symlink is not supported on this platform: {}",
            source.display()
        ),
    ))
}

/// Copies one file and flushes it to disk before returning.
fn copy_file_synced(source: &Path, target: &Path) -> io::Result<()> {
    ensure_parent(target)?;
    let mut input = File::open(source)?;
    let permissions = input.metadata()?.permissions();
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    io::copy(&mut input, &mut output)?;
    output.set_permissions(permissions)?;
    output.sync_all()?;
    Ok(())
}

fn normalized_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Copies a file, symlink or folder tree to `target`, creating folders as
/// needed. Entries are classified with `symlink_metadata`, which does not
/// follow links. A symlink is recreated as a symlink and never followed,
/// so a link that points at the tree or at one of its ancestors cannot
/// make the recursion loop. A dangling symlink copies like any other,
/// because `read_link` does not need its target to exist. The caller
/// removes the source only after this copy has fully succeeded. Files are
/// synced before this returns.
pub(crate) fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    copy_tree_with(source, target, None)
}

/// Like [`copy_tree`], for a folder move that will delete the source. A
/// relative symlink that leaves `source` would break at the new path, so it
/// is refused before the source is removed. Copied files are synced.
pub(crate) fn copy_tree_for_move(source: &Path, target: &Path) -> io::Result<()> {
    copy_tree_with(source, target, Some(&normalized_lexical(source)))
}

fn copy_tree_with(source: &Path, target: &Path, move_root: Option<&Path>) -> io::Result<()> {
    let file_type = std::fs::symlink_metadata(source)?.file_type();
    if file_type.is_symlink() {
        if let Some(root) = move_root {
            let link = std::fs::read_link(source)?;
            if link.is_relative() {
                let parent = source.parent().unwrap_or(root);
                let resolved = normalized_lexical(&parent.join(&link));
                if !resolved.starts_with(root) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "the relative symlink {} points outside the moved folder",
                            source.display()
                        ),
                    ));
                }
            }
        }
        return copy_symlink(source, target);
    }
    if !file_type.is_dir() {
        return copy_file_synced(source, target);
    }
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        copy_tree_with(&entry.path(), &target.join(entry.file_name()), move_root)?;
    }
    Ok(())
}

/// Reads a library root folder. Returns true when it has at least one entry.
/// A missing, unreadable or non-directory root is an error naming the root.
fn read_root_on_disk(root: &Path) -> io::Result<bool> {
    let meta = match std::fs::metadata(root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("root folder {} does not exist", root.display()),
            ));
        }
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("root folder {} cannot be read, {error}", root.display()),
            ));
        }
    };
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("root folder {} is not a directory", root.display()),
        ));
    }
    let mut entries = std::fs::read_dir(root).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("root folder {} cannot be read, {error}", root.display()),
        )
    })?;
    match entries.next() {
        None => Ok(false),
        Some(Ok(_)) => Ok(true),
        Some(Err(error)) => Err(io::Error::new(
            error.kind(),
            format!("root folder {} cannot be read, {error}", root.display()),
        )),
    }
}

/// Checks that a library root folder is a readable directory on disk.
#[cfg(test)]
pub(crate) fn check_root_on_disk(root: &Path) -> io::Result<()> {
    read_root_on_disk(root).map(|_| ())
}

/// Checks the root folder before a delete that discards `source`. A missing
/// source with an empty root folder is refused because the root may be an
/// unmounted mount point.
pub(crate) fn check_root_for_source_on_disk(root: &Path, source: &Path) -> io::Result<()> {
    let has_entries = read_root_on_disk(root)?;
    let source_missing = matches!(
        std::fs::symlink_metadata(source),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    );
    if !has_entries && source_missing {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "root folder {} is empty and {} is missing",
                root.display(),
                source.display()
            ),
        ));
    }
    Ok(())
}

/// Classifies a source that vanished during a delete. The missing source
/// counts as gone unless the root folder is gone or empty with it.
fn classify_missing_move(root: &Path, source: &Path) -> io::Result<MoveVerdict> {
    check_root_for_source_on_disk(root, source)?;
    if source_is_gone(source)? {
        Ok(MoveVerdict::Gone)
    } else {
        Ok(MoveVerdict::SourceStillThere)
    }
}

/// Checks `root` and `source` off the async runtime.
pub(crate) async fn check_root_for_source(root: &str, source: &Path) -> io::Result<()> {
    let root = PathBuf::from(root);
    let source = source.to_path_buf();
    tokio::task::spawn_blocking(move || check_root_for_source_on_disk(&root, &source))
        .await
        .map_err(|error| io::Error::other(error.to_string()))?
}

/// Checks the root folder and source and maps a failure to the delete problem.
pub(crate) async fn ensure_root_for_source(root: &str, source: &Path) -> Result<(), Problem> {
    check_root_for_source(root, source)
        .await
        .map_err(|error| root_unavailable(Path::new(root), error))
}

/// The detail for a delete that cannot use its library root folder.
pub(crate) fn root_unavailable_detail(error: impl std::fmt::Display) -> String {
    format!("Nothing was deleted because {error}. Check the mount and permissions, then try again.")
}

/// The problem for a delete that cannot see its library root folder.
pub(crate) fn root_unavailable(root: &Path, error: impl std::fmt::Display) -> Problem {
    tracing::error!(root = %root.display(), %error, "library root folder is not available");
    let mut problem = Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "library_root_unavailable",
        "Library root folder is not available",
    );
    problem.detail = Some(root_unavailable_detail(error));
    problem
}

/// Moves a file or folder into the bin, or deletes it when the bin is off.
/// Returns true when the source was already gone.
fn discard_with_outcome(bin: Option<&Path>, source: &Path, relative: &str) -> io::Result<bool> {
    match bin {
        Some(bin) => move_into_outcome(bin, source, relative, Utc::now()),
        None => {
            if source_is_gone(source)? {
                return Ok(true);
            }
            remove(source)?;
            Ok(false)
        }
    }
}

/// Moves a file or folder into the bin, or deletes it when the bin is off.
pub(crate) fn discard_with(bin: Option<&Path>, source: &Path, relative: &str) -> io::Result<()> {
    discard_with_outcome(bin, source, relative).map(|_| ())
}

/// Checks that `bin` does not overlap a library root folder.
pub(crate) async fn validate_bin(db: &db::DatabaseConnection, bin: &Path) -> io::Result<()> {
    let roots = db::root_folders::list(db).await.map_err(io::Error::other)?;
    if roots
        .iter()
        .any(|root| paths_overlap(bin, Path::new(&root.path)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recycle bin path overlaps a library root folder",
        ));
    }
    Ok(())
}

/// Resolves the configured recycle bin once and checks it against the root
/// folders.
pub(crate) async fn resolve(state: &AppState) -> io::Result<Option<PathBuf>> {
    let bin = path(state).await?;
    if let Some(bin) = &bin {
        validate_bin(&state.db, bin).await?;
    }
    Ok(bin)
}

async fn classify_in_blocking(root: &Path, source: PathBuf) -> Result<MoveVerdict, Problem> {
    let check_root = root.to_path_buf();
    tokio::task::spawn_blocking(move || classify_missing_move(&check_root, &source))
        .await
        .map_err(|error| root_unavailable(root, error.to_string()))?
        .map_err(|error| root_unavailable(root, error))
}

/// Discards `source` on a delete path inside `root`. Refuses a missing,
/// unreadable or non-directory root, and an empty root when `source` is
/// missing, because the root may be an unmounted mount point. A source that
/// disappears after the check counts as discarded unless the root vanished.
pub(crate) async fn discard_in_root(
    state: &AppState,
    root: &str,
    source: PathBuf,
    relative: &str,
) -> Result<(), Problem> {
    ensure_root_for_source(root, &source).await?;
    let root_path = PathBuf::from(root);
    let source_for_check = source.clone();
    let bin = resolve(state).await.map_err(discard_failed)?;
    let relative = relative.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        discard_with_outcome(bin.as_deref(), &source, &relative)
    })
    .await
    .map_err(|error| discard_failed(io::Error::other(error.to_string())))?;
    match result {
        Ok(false) => Ok(()),
        Ok(true) => {
            if classify_in_blocking(&root_path, source_for_check).await? == MoveVerdict::Gone {
                Ok(())
            } else {
                Err(discard_failed(io::Error::other(
                    "the source appeared after the discard",
                )))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if classify_in_blocking(&root_path, source_for_check).await? == MoveVerdict::Gone {
                Ok(())
            } else {
                Err(discard_failed(error))
            }
        }
        Err(error) => Err(discard_failed(error)),
    }
}

/// The path of the kept copy when a discard copied its source into the bin
/// but could not remove the source afterwards.
pub(crate) fn kept_copy_path<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Path> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(failure) = error.downcast_ref::<SourceRemovalFailed>() {
            return Some(&failure.target);
        }
        if let Some(io_error) = error.downcast_ref::<io::Error>()
            && let Some(inner) = io_error.get_ref()
            && let Some(failure) = inner.downcast_ref::<SourceRemovalFailed>()
        {
            return Some(&failure.target);
        }
        current = error.source();
    }
    None
}

/// The problem for a failed discard. Discarding runs before the library
/// row is deleted, so a failure deletes nothing the user asked to remove;
/// the detail says so instead of a bare internal error, so the surviving
/// record is not mistaken for a silently lost delete. When the copy finished
/// but the source could not be removed, the detail says where the kept copy
/// is. The underlying error is logged, not returned, like the other internal
/// failures.
pub(crate) fn discard_failed(error: io::Error) -> Problem {
    tracing::error!(%error, "recycle bin discard");
    let mut problem = Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "recycle_bin_discard_failed",
        "Could not discard the file or folder",
    );
    let detail = match kept_copy_path(&error) {
        Some(path) => format!(
            "The file or folder could not be fully removed after it was copied. \
             A full copy is kept in the recycle bin at {}. Check permissions \
             and remove the rest of the original, or move the copy back by hand.",
            path.display()
        ),
        None => "Nothing was deleted: the file or folder could not be moved to the recycle bin \
                 (or removed when the bin is off). Check the recycle bin path and \
                 permissions, then try again."
            .to_owned(),
    };
    problem.detail = Some(detail);
    problem
}

/// Deletes timestamp directories older than `retention_days`. A missing bin
/// folder counts as nothing to clean.
pub(crate) fn cleanup_dir(bin: &Path, retention_days: i64, now: DateTime<Utc>) -> io::Result<()> {
    let entries = match std::fs::read_dir(bin) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(entries) => entries,
    };
    let cutoff = now - Duration::days(retention_days.max(0));
    let mut failures = 0;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let stamp_name = name
            .split_once('-')
            .map_or(name.as_ref(), |(stamp, _)| stamp);
        let Ok(stamp) = NaiveDateTime::parse_from_str(stamp_name, STAMP_FORMAT) else {
            continue;
        };
        if stamp >= cutoff.naive_utc() {
            continue;
        }
        let path = entry.path();
        if let Err(error) = std::fs::remove_dir_all(&path) {
            tracing::warn!(path = %path.display(), %error, "could not clean the recycle bin");
            failures += 1;
        }
    }
    if failures > 0 {
        return Err(io::Error::other(format!(
            "could not remove {failures} recycle bin entries"
        )));
    }
    Ok(())
}

/// Runs one cleanup. Returns the error that stopped it, if one did.
pub async fn cleanup(state: &AppState) -> Result<(), String> {
    let Some(bin) = path(state).await.map_err(|error| error.to_string())? else {
        return Ok(());
    };
    let retention = retention_days(state)
        .await
        .map_err(|error| error.to_string())?;
    tokio::task::spawn_blocking(move || cleanup_dir(&bin, retention, Utc::now()))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecycleBinPatch {
    /// The recycle bin folder. Empty turns the bin off.
    path: Option<String>,
    /// How long a discarded file is kept, in days.
    retention_days: Option<i64>,
    /// How often the cleanup task runs, in hours.
    cleanup_interval_hours: Option<i64>,
}

/// The recycle bin settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecycleBinSettings {
    /// The recycle bin folder. Empty means off: files are deleted as before.
    path: String,
    /// How long a discarded file is kept, in days.
    retention_days: i64,
    /// How often the cleanup task runs, in hours.
    cleanup_interval_hours: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They are
    /// read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

const FIELDS: [(&str, &str); 3] = [
    ("path", PATH_KEY),
    ("retentionDays", RETENTION_KEY),
    ("cleanupIntervalHours", CLEANUP_INTERVAL_KEY),
];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "recycle bin settings");
    Problem::internal()
}

async fn current(state: &AppState) -> Result<RecycleBinSettings, Problem> {
    Ok(RecycleBinSettings {
        path: text(state, PATH_KEY)
            .await
            .map_err(failed)?
            .unwrap_or_default(),
        retention_days: number(state, RETENTION_KEY, DEFAULT_RETENTION_DAYS)
            .await
            .map_err(failed)?,
        cleanup_interval_hours: number(state, CLEANUP_INTERVAL_KEY, DEFAULT_CLEANUP_HOURS)
            .await
            .map_err(failed)?,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

fn check_path(value: &str) -> Result<(), Problem> {
    if value.is_empty() {
        return Ok(());
    }
    if !Path::new(value).is_absolute() {
        return Err(Problem::validation(
            "path",
            "must be an absolute path or empty",
        ));
    }
    Ok(())
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    let normalize = |path: &Path| {
        // Resolve the deepest existing ancestor so a bin that does not exist
        // yet compares in the same form as an existing root folder.
        let mut tail = Vec::new();
        let mut base = path;
        let mut resolved = loop {
            if let Ok(found) = std::fs::canonicalize(base) {
                break found;
            }
            match (base.parent(), base.file_name()) {
                (Some(parent), Some(name)) => {
                    tail.push(name.to_owned());
                    base = parent;
                }
                _ => break path.to_path_buf(),
            }
        };
        resolved.extend(tail.iter().rev());
        resolved
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect::<Vec<_>>()
    };
    let left = normalize(left);
    let right = normalize(right);
    left.starts_with(&right) || right.starts_with(&left)
}

async fn check_root_overlap(state: &AppState, value: &str) -> Result<(), Problem> {
    if value.is_empty() {
        return Ok(());
    }
    let roots = db::root_folders::list(&state.db).await.map_err(failed)?;
    if roots
        .iter()
        .any(|root| paths_overlap(Path::new(value), Path::new(&root.path)))
    {
        return Err(Problem::validation(
            "path",
            "must not overlap a library root folder",
        ));
    }
    Ok(())
}

fn check_range(field: &str, value: i64, low: i64, high: i64) -> Result<(), Problem> {
    if !(low..=high).contains(&value) {
        return Err(Problem::validation(
            field,
            &format!("must be between {low} and {high}"),
        ));
    }
    Ok(())
}

/// The recycle bin settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/recycle-bin",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = RecycleBinSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_recycle_bin(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<RecycleBinSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the recycle bin settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/recycle-bin",
    tag = "settings",
    request_body = RecycleBinPatch,
    responses(
        (status = 200, description = "The settings after the change", body = RecycleBinSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_recycle_bin(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<RecycleBinPatch>,
) -> Result<Json<RecycleBinSettings>, Problem> {
    let sent = [
        body.path.is_some(),
        body.retention_days.is_some(),
        body.cleanup_interval_hours.is_some(),
    ];
    for ((_, key), sent) in FIELDS.iter().zip(sent) {
        if sent && state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
    }

    let path = body.path.as_deref().map(str::trim).map(str::to_owned);
    if let Some(value) = &path {
        check_path(value)?;
        check_root_overlap(&state, value).await?;
    }
    if let Some(value) = body.retention_days {
        check_range("retentionDays", value, 1, 3650)?;
    }
    if let Some(value) = body.cleanup_interval_hours {
        check_range("cleanupIntervalHours", value, 1, 8760)?;
    }

    let before = current(&state).await?;
    let db = &state.db;
    if let Some(value) = &path {
        set_string(db, PATH_KEY, value).await.map_err(failed)?;
    }
    if let Some(value) = body.retention_days {
        set_i64(db, RETENTION_KEY, value).await.map_err(failed)?;
    }
    if let Some(value) = body.cleanup_interval_hours {
        set_i64(db, CLEANUP_INTERVAL_KEY, value)
            .await
            .map_err(failed)?;
        state.reschedule_tasks();
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field("path", before.path.clone(), after.path.clone())
        .field("retentionDays", before.retention_days, after.retention_days)
        .field(
            "cleanupIntervalHours",
            before.cleanup_interval_hours,
            after.cleanup_interval_hours,
        );
    let event = Event::new("setting.updated")
        .target("setting", "recycle_bin")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::ConnectionTrait;

    #[test]
    fn without_a_bin_the_file_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("movie.mkv");
        std::fs::write(&source, b"movie").unwrap();
        discard_with(None, &source, "Movie/movie.mkv").unwrap();
        assert!(!source.exists());
        let before = dir.path().join("gone.mkv");
        discard_with(None, &before, "Movie/gone.mkv").unwrap();
    }

    #[test]
    fn a_missing_source_is_discarded_without_a_timestamp_directory() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let source = dir.path().join("gone.mkv");
        discard_with(Some(&bin), &source, "The Movie (2020)/gone.mkv").unwrap();
        assert!(
            !bin.exists(),
            "the bin must not be created for a missing source"
        );
        std::fs::create_dir(&bin).unwrap();
        discard_with(Some(&bin), &source, "The Movie (2020)/gone.mkv").unwrap();
        assert!(
            std::fs::read_dir(&bin).unwrap().next().is_none(),
            "no empty timestamp folder may be left in the bin"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_source_metadata_error_stops_the_discard() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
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
        let error = discard_with(Some(&bin), &source, "The Movie (2020)/bad.mkv").unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        assert!(!bin.exists());
    }

    #[test]
    fn the_root_folder_must_be_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        let missing = check_root_on_disk(&root).unwrap_err();
        assert!(missing.to_string().contains("root folder"), "{missing}");
        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        let not_dir = check_root_on_disk(&file).unwrap_err();
        assert!(not_dir.to_string().contains("not a directory"), "{not_dir}");
        std::fs::create_dir(&root).unwrap();
        check_root_on_disk(&root).unwrap();
        std::fs::write(root.join("entry.mkv"), b"x").unwrap();
        check_root_on_disk(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_root_folder_is_refused() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&root).is_ok() {
            // Running as root bypasses the permission bits.
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        let error = check_root_on_disk(&root).unwrap_err();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(error.to_string().contains("root folder"), "{error}");
        assert!(error.to_string().contains("cannot be read"), "{error}");
    }

    #[test]
    fn a_missing_source_with_an_empty_root_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        std::fs::create_dir(&root).unwrap();
        let source = root.join("gone.mkv");
        let error = check_root_for_source_on_disk(&root, &source).unwrap_err();
        assert!(error.to_string().contains("is empty"), "{error}");
        std::fs::write(root.join("other.mkv"), b"x").unwrap();
        check_root_for_source_on_disk(&root, &source).unwrap();
    }

    #[test]
    fn a_missing_source_after_the_move_check_counts_as_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("other.mkv"), b"x").unwrap();
        let source = root.join("gone.mkv");
        assert_eq!(
            classify_missing_move(&root, &source).unwrap(),
            MoveVerdict::Gone
        );
    }

    #[test]
    fn a_missing_or_empty_root_after_the_move_check_stays_a_root_problem() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        let source = root.join("gone.mkv");
        let missing = classify_missing_move(&root, &source).unwrap_err();
        assert!(missing.to_string().contains("root folder"), "{missing}");
        std::fs::create_dir(&root).unwrap();
        let empty = classify_missing_move(&root, &source).unwrap_err();
        assert!(empty.to_string().contains("is empty"), "{empty}");
        std::fs::write(&source, b"x").unwrap();
        assert_eq!(
            classify_missing_move(&root, &source).unwrap(),
            MoveVerdict::SourceStillThere
        );
    }

    #[test]
    fn an_unavailable_root_problem_has_its_own_code_and_title() {
        let problem = root_unavailable(
            Path::new("/library"),
            io::Error::new(
                io::ErrorKind::NotFound,
                "root folder /library does not exist",
            ),
        );
        assert_eq!(problem.status, 500);
        assert_eq!(problem.code, "library_root_unavailable");
        assert_eq!(problem.title, "Library root folder is not available");
        let detail = problem.detail.as_deref().unwrap_or_default();
        assert!(detail.starts_with("Nothing was deleted"), "{detail}");
        assert!(detail.contains("root folder /library"), "{detail}");
    }

    #[test]
    fn a_discarded_file_lands_under_a_timestamp_directory() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let source = dir.path().join("movie.mkv");
        std::fs::write(&source, b"movie").unwrap();
        discard_with(Some(&bin), &source, "The Movie (2020)/movie.mkv").unwrap();
        assert!(!source.exists());
        let stamps: Vec<_> = std::fs::read_dir(&bin)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(stamps.len(), 1);
        let target = stamps[0].path().join("The Movie (2020)").join("movie.mkv");
        assert_eq!(std::fs::read(&target).unwrap(), b"movie");
    }

    #[test]
    fn concurrent_discards_reserve_distinct_timestamp_directories() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let now = Utc::now();
        let handles: Vec<_> = (0..2)
            .map(|n| {
                let bin = bin.clone();
                let dir = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    let source = dir.join(format!("source-{n}"));
                    std::fs::write(&source, [n as u8]).unwrap();
                    move_into(&bin, &source, "Movie/movie.mkv", now).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let count = std::fs::read_dir(bin)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.path().join("Movie/movie.mkv").exists())
            .count();
        assert_eq!(count, 2);
    }

    #[test]
    fn overlapping_paths_are_rejected_and_siblings_are_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        std::fs::create_dir_all(&root).unwrap();
        assert!(paths_overlap(&root.join("bin"), &root));
        assert!(paths_overlap(&root, &root));
        assert!(paths_overlap(root.parent().unwrap(), &root));
        assert!(!paths_overlap(&dir.path().join("other"), &root));
    }

    #[test]
    fn cleanup_reports_entries_that_could_not_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let old = (Utc::now() - Duration::days(9))
            .format(STAMP_FORMAT)
            .to_string();
        std::fs::write(dir.path().join(old), b"not a directory").unwrap();
        let error = cleanup_dir(dir.path(), 7, Utc::now()).unwrap_err();
        assert!(error.to_string().contains("could not remove 1"));
    }

    #[test]
    fn a_discarded_folder_lands_under_a_timestamp_directory() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let source = dir.path().join("The Movie (2020)");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("movie.mkv"), b"movie").unwrap();
        discard_with(Some(&bin), &source, "The Movie (2020)").unwrap();
        assert!(!source.exists());
        let stamp = std::fs::read_dir(&bin)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(stamp.join("The Movie (2020)/movie.mkv").exists());
    }

    #[test]
    fn cleanup_removes_old_directories_and_keeps_new_ones() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let old = now - Duration::days(10);
        let fresh = now - Duration::days(1);
        let old_dir = dir.path().join(old.format(STAMP_FORMAT).to_string());
        let fresh_dir = dir.path().join(fresh.format(STAMP_FORMAT).to_string());
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&fresh_dir).unwrap();
        std::fs::write(old_dir.join("movie.mkv"), b"old").unwrap();
        cleanup_dir(dir.path(), 7, now).unwrap();
        assert!(!old_dir.exists());
        assert!(fresh_dir.exists());
    }

    #[test]
    fn a_missing_bin_is_nothing_to_clean() {
        let dir = tempfile::tempdir().unwrap();
        cleanup_dir(&dir.path().join("absent"), 7, Utc::now()).unwrap();
    }

    /// A rename that is refused (another filesystem) with a closure, as
    /// the importer tests simulate a cross-device hardlink.
    fn refused(source: &Path, target: &Path) -> io::Result<()> {
        let _ = (source, target);
        Err(io::Error::other("rename refused: cross-device move"))
    }

    #[test]
    fn a_file_whose_rename_is_refused_is_copied_then_removed() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("movie.mkv");
        std::fs::write(&source, b"movie").unwrap();
        let target = dir.path().join("copy").join("movie.mkv");
        rename_or_copy(&source, &target, refused).unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"movie");
    }

    #[test]
    fn a_folder_whose_rename_is_refused_is_copied_recursively_then_removed() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("The Movie (2020)");
        std::fs::create_dir_all(source.join("Season 1")).unwrap();
        std::fs::create_dir_all(source.join("empty")).unwrap();
        std::fs::write(source.join("movie.mkv"), b"movie").unwrap();
        std::fs::write(source.join("movie.en.srt"), b"subs").unwrap();
        std::fs::write(source.join("Season 1/episode.mkv"), b"episode").unwrap();
        let target = dir.path().join("copy").join("The Movie (2020)");
        rename_or_copy(&source, &target, refused).unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(target.join("movie.mkv")).unwrap(), b"movie");
        assert_eq!(std::fs::read(target.join("movie.en.srt")).unwrap(), b"subs");
        assert_eq!(
            std::fs::read(target.join("Season 1/episode.mkv")).unwrap(),
            b"episode"
        );
        assert!(target.join("empty").is_dir());
    }

    #[test]
    fn a_failed_copy_of_a_missing_source_leaves_no_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("absent-folder");
        let target = dir.path().join("copy").join("absent-folder");
        let error = rename_or_copy(&source, &target, refused).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_its_own_ancestor_is_copied_as_a_link_and_the_copy_terminates() {
        let dir = tempfile::tempdir().unwrap();
        // A file in the ancestor the loop link points at. It must survive
        // both the copy and the removal of the source tree.
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, b"keep me").unwrap();
        let source = dir.path().join("The Movie (2020)");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("movie.mkv"), b"movie").unwrap();
        std::os::unix::fs::symlink("movie.mkv", source.join("episode-link.mkv")).unwrap();
        std::os::unix::fs::symlink("..", source.join("loop")).unwrap();
        let target = dir.path().join("copy").join("The Movie (2020)");
        rename_or_copy(&source, &target, refused).unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(target.join("movie.mkv")).unwrap(), b"movie");
        let file_link = target.join("episode-link.mkv");
        assert!(
            std::fs::symlink_metadata(&file_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_link(&file_link).unwrap(),
            Path::new("movie.mkv")
        );
        assert_eq!(std::fs::read(&file_link).unwrap(), b"movie");
        let ancestor_link = target.join("loop");
        assert!(
            std::fs::symlink_metadata(&ancestor_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link is kept as a link, not copied as a tree"
        );
        assert_eq!(std::fs::read_link(&ancestor_link).unwrap(), Path::new(".."));
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep me");
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_copied_as_a_link_and_the_source_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("The Movie (2020)");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("movie.mkv"), b"movie").unwrap();
        std::os::unix::fs::symlink("nowhere.mkv", source.join("dangling.mkv")).unwrap();
        let target = dir.path().join("copy").join("The Movie (2020)");
        rename_or_copy(&source, &target, refused).unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(target.join("movie.mkv")).unwrap(), b"movie");
        let dangling = target.join("dangling.mkv");
        assert!(
            std::fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_link(&dangling).unwrap(),
            Path::new("nowhere.mkv")
        );
    }

    #[test]
    fn a_failed_discard_problem_says_nothing_was_deleted() {
        let problem = discard_failed(io::Error::other("the bin is full"));
        assert_eq!(problem.status, 500);
        assert_eq!(problem.code, "recycle_bin_discard_failed");
        assert_eq!(problem.title, "Could not discard the file or folder");
        let detail = problem.detail.as_deref().unwrap_or_default();
        assert!(detail.starts_with("Nothing was deleted"), "{detail}");
    }

    #[test]
    fn a_failed_source_removal_keeps_the_copy_in_the_bin_and_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let source = dir.path().join("The Movie (2020)");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("movie.mkv"), b"movie").unwrap();
        let now = Utc::now();
        let target = bin
            .join(now.format(STAMP_FORMAT).to_string())
            .join("The Movie (2020)");
        let error = move_into_outcome_with(&bin, &source, "The Movie (2020)", now, |from, to| {
            rename_or_copy_with(from, to, refused, |source| {
                std::fs::remove_file(source.join("movie.mkv")).unwrap();
                Err(io::Error::other("injected source removal failure"))
            })
        })
        .unwrap_err();
        let target_text = target.to_string_lossy().into_owned();
        let message = error.to_string();
        assert!(message.contains(&target_text), "{message}");
        assert_eq!(std::fs::read(target.join("movie.mkv")).unwrap(), b"movie");
        assert!(
            !source.join("movie.mkv").exists(),
            "the source was partly removed"
        );
        let problem = discard_failed(error);
        let detail = problem.detail.as_deref().unwrap_or_default();
        assert!(detail.contains(&target_text), "{detail}");
        assert!(detail.contains("file or folder"), "{detail}");
    }

    #[tokio::test]
    async fn a_failed_subtitle_discard_names_the_kept_copy() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let source = dir.path().join("episode.en.srt");
        std::fs::write(&source, b"subtitle").unwrap();
        let now = Utc::now();
        let target = bin
            .join(now.format(STAMP_FORMAT).to_string())
            .join("episode.en.srt");
        let error = move_into_outcome_with(&bin, &source, "episode.en.srt", now, |from, to| {
            rename_or_copy_with(from, to, refused, |_| {
                Err(io::Error::other("injected source removal failure"))
            })
        })
        .unwrap_err();
        let target_text = target.to_string_lossy().into_owned();
        let problem = crate::subtitles::subtitle_discard_failed(
            crate::subtitles::DiscardSubtitlesError::Discard(error),
        );
        let detail = problem.detail.as_deref().unwrap_or_default();
        assert!(detail.contains(&target_text), "{detail}");
        assert_eq!(std::fs::read(&target).unwrap(), b"subtitle");
    }

    #[tokio::test]
    async fn setting_read_errors_keep_the_database_error_as_source() {
        let (db, _db_dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        state
            .db
            .execute_unprepared("DROP TABLE settings")
            .await
            .unwrap();

        let error = path(&state).await.unwrap_err();
        let source = std::error::Error::source(&error).expect("path error source");
        assert!(source.downcast_ref::<DbErr>().is_some(), "{source}");

        let mut state = state;
        state.settings_overrides = db::settings::Overrides::from_vars([(
            "UNSEENARR_SETTING_RECYCLE_BIN_PATH".to_owned(),
            "/recycle".to_owned(),
        )]);
        let error = retention_days(&state).await.unwrap_err();
        let source = std::error::Error::source(&error).expect("retention error source");
        assert!(source.downcast_ref::<DbErr>().is_some(), "{source}");
    }

    #[tokio::test]
    async fn cleanup_fails_when_the_path_cannot_be_read() {
        let (db, _db_dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        state
            .db
            .execute_unprepared("DROP TABLE settings")
            .await
            .unwrap();
        let error = cleanup(&state).await.unwrap_err();
        assert!(
            error.contains("could not read the recycle bin path"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn cleanup_fails_when_the_retention_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let old = (Utc::now() - Duration::days(9))
            .format(STAMP_FORMAT)
            .to_string();
        std::fs::create_dir_all(bin.join(&old)).unwrap();
        let (db, _db_dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.settings_overrides = db::settings::Overrides::from_vars([(
            "UNSEENARR_SETTING_RECYCLE_BIN_PATH".to_owned(),
            bin.to_string_lossy().into_owned(),
        )]);
        state
            .db
            .execute_unprepared("DROP TABLE settings")
            .await
            .unwrap();
        let error = cleanup(&state).await.unwrap_err();
        assert!(
            error.contains("could not read the recycle bin retention"),
            "{error}"
        );
        assert!(bin.join(&old).exists(), "cleanup must not run");
    }

    #[tokio::test]
    async fn a_setting_read_error_fails_the_discard_and_keeps_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        std::fs::create_dir(&root).unwrap();
        let source = root.join("movie.mkv");
        std::fs::write(&source, b"movie").unwrap();
        let (db, _db_dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let bin = dir.path().join("bin");
        db::settings::set_string(&state.db, PATH_KEY, &bin.to_string_lossy())
            .await
            .unwrap();
        state
            .db
            .execute_unprepared("DROP TABLE settings")
            .await
            .unwrap();

        assert!(path(&state).await.is_err());
        let problem = discard_in_root(&state, root.to_str().unwrap(), source.clone(), "movie.mkv")
            .await
            .unwrap_err();
        assert_eq!(problem.code, "recycle_bin_discard_failed");
        assert_eq!(std::fs::read(&source).unwrap(), b"movie");
        assert!(!bin.exists(), "the recycle bin must not be touched");
    }

    #[test]
    fn a_relative_path_cannot_climb_out_of_the_bin() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("movie.mkv");
        std::fs::write(&source, b"movie").unwrap();
        move_into(
            &dir.path().join("bin"),
            &source,
            "../../escape.mkv",
            Utc::now(),
        )
        .unwrap();
        assert!(!dir.path().join("escape.mkv").exists());
    }
}
