//! Database backups (issue #111, docs/13-deployment.md).
//!
//! A backup is a `VACUUM INTO` copy of the live database in the backups
//! directory. A restore is staged: the request writes a marker file, and the
//! next start swaps the chosen backup in before the database opens.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio_util::io::ReaderStream;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead, SystemBackup};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Setting for the backup interval, in hours.
pub const INTERVAL_KEY: &str = "tasks.backup_interval_hours";
/// Setting for how many backups are kept.
pub const RETENTION_KEY: &str = "backups.retention";
const DEFAULT_INTERVAL_HOURS: i64 = 24;
const DEFAULT_RETENTION: i64 = 7;

const MARKER: &str = "restore-pending.json";
const APPLYING: &str = "restore-pending.applying";
const MAX_MARKER_SIZE: u64 = 64 * 1024;
const DB_FILE: &str = "unseenarr.db";
const STAGED_FILE: &str = "unseenarr.db.restoring";
const STAGED_COPY: &str = "unseenarr.db.restoring.partial";
const SAFETY_PREFIX: &str = "unseenarr.db.before-restore-";

/// The database file and the files SQLite keeps beside it.
const SIDECARS: [&str; 4] = ["", "-wal", "-shm", "-journal"];

/// Moves sidecars before the main file so the main file is only moved once its
/// sidecars are already in the safety group.
const MOVE_ORDER: [&str; 4] = ["-wal", "-shm", "-journal", ""];

/// Serializes create, delete and restore, so a scheduled run and a request
/// never overlap.
static LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// One backup file.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    /// The file name, `unseenarr-<UTC timestamp>.db`.
    id: String,
    size_bytes: u64,
    /// When the file was written (RFC 3339, UTC).
    created_at: String,
}

/// The backups, newest first.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupList {
    items: Vec<BackupInfo>,
    /// The backup the next start restores, when one is staged.
    pending_restore: Option<String>,
}

/// The backup settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupSettings {
    /// Hours between scheduled backups (1 to 8760).
    interval_hours: i64,
    /// Scheduled and manual backups kept; older ones are deleted (1 to 100).
    retention: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They are
    /// read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupSettingsPatch {
    interval_hours: Option<i64>,
    retention: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct Marker {
    id: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Applying {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stamp: Option<String>,
}

/// Test hook that panics at a chosen filesystem step. Production builds have no
/// fields and `tick` does nothing.
#[derive(Default)]
struct Progress {
    #[cfg(test)]
    stop_after: Option<usize>,
    #[cfg(test)]
    fail_rename_to: Option<PathBuf>,
    #[cfg(test)]
    step: usize,
}

impl Progress {
    fn tick(&mut self) {
        #[cfg(test)]
        {
            self.step += 1;
            if self.stop_after == Some(self.step) {
                panic!("restore stopped by test");
            }
        }
    }

    fn before_rename(&mut self, to: &Path) -> io::Result<()> {
        #[cfg(test)]
        if self.fail_rename_to.as_deref() == Some(to) {
            return Err(io::Error::other("rename failed by test"));
        }
        #[cfg(not(test))]
        let _ = to;
        Ok(())
    }
}

async fn rename_step(from: &Path, to: &Path, progress: &mut Progress) -> io::Result<()> {
    progress.before_rename(to)?;
    tokio::fs::rename(from, to).await
}

/// A restore error and whether the live database is known to be intact.
#[derive(Debug)]
struct RestoreFailure {
    error: io::Error,
    live_intact: bool,
}

impl RestoreFailure {
    fn intact(error: impl Into<io::Error>) -> Self {
        Self {
            error: error.into(),
            live_intact: true,
        }
    }

    fn incomplete(error: impl Into<io::Error>) -> Self {
        Self {
            error: error.into(),
            live_intact: false,
        }
    }
}

impl std::fmt::Display for RestoreFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, formatter)
    }
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "backup");
    Problem::internal()
}

fn invalid() -> Problem {
    Problem::new(
        StatusCode::BAD_REQUEST,
        "invalid_backup",
        "Invalid backup id",
    )
}

fn timestamp() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H-%M-%S-%3fZ")
        .to_string()
}

/// `unseenarr-YYYY-MM-DDTHH-MM-SS-mmmZ.db` and nothing else: no separator,
/// no `..`, no other file in the directory.
fn valid_id(id: &str) -> bool {
    let Some(stamp) = id
        .strip_prefix("unseenarr-")
        .and_then(|rest| rest.strip_suffix(".db"))
    else {
        return false;
    };
    const SHAPE: &[u8; 24] = b"dddd-dd-ddTdd-dd-dd-dddZ";
    stamp.len() == SHAPE.len()
        && stamp.bytes().zip(SHAPE).all(|(byte, shape)| match shape {
            b'd' => byte.is_ascii_digit(),
            other => byte == *other,
        })
}

fn marker_path(dir: &Path) -> PathBuf {
    dir.join(MARKER)
}

fn applying_path(dir: &Path) -> PathBuf {
    dir.join(APPLYING)
}

fn staged_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STAGED_FILE)
}

fn staged_copy_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STAGED_COPY)
}

fn safety_path(dir: &Path, stamp: &str, suffix: &str) -> PathBuf {
    dir.join(format!("{DB_FILE}.before-restore-{stamp}{suffix}"))
}

async fn remove_file_if_exists(path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error, path = %path.display(), "remove file failed");
    }
}

async fn remove_sidecars(path: &Path) {
    let Some(parent) = path.parent() else {
        return;
    };
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    for suffix in SIDECARS {
        if suffix.is_empty() {
            continue;
        }
        remove_file_if_exists(&parent.join(format!("{name}{suffix}"))).await;
    }
}

async fn discard_staging(data_dir: &Path) {
    for base in [STAGED_FILE, STAGED_COPY] {
        let path = data_dir.join(base);
        remove_sidecars(&path).await;
        remove_file_if_exists(&path).await;
    }
}

#[cfg(unix)]
async fn sync_dir(path: &Path) {
    match tokio::fs::File::open(path).await {
        Ok(dir) => {
            if let Err(error) = dir.sync_all().await {
                tracing::warn!(%error, path = %path.display(), "sync directory failed");
            }
        }
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "open directory to sync failed");
        }
    }
}

#[cfg(not(unix))]
async fn sync_dir(_path: &Path) {}

async fn fail_applying(dir: &Path) {
    let applying = applying_path(dir);
    let failed = dir.join(format!(
        "restore-pending.failed-{}",
        chrono::Utc::now().timestamp_millis()
    ));
    if let Err(error) = tokio::fs::rename(&applying, &failed).await {
        tracing::error!(%error, "rename restore marker");
    }
}

/// Whether `path` is a regular file, not a symlink.
async fn is_file(path: &Path) -> bool {
    tokio::fs::symlink_metadata(path)
        .await
        .is_ok_and(|meta| meta.file_type().is_file())
}

/// The backup ids in `dir`, newest first.
async fn list_ids(dir: &Path) -> io::Result<Vec<String>> {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut ids = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if valid_id(&name) && entry.file_type().await.is_ok_and(|kind| kind.is_file()) {
            ids.push(name);
        }
    }
    ids.sort_unstable_by(|a, b| b.cmp(a));
    Ok(ids)
}

async fn info(dir: &Path, id: &str) -> io::Result<BackupInfo> {
    let meta = tokio::fs::symlink_metadata(dir.join(id)).await?;
    let created: chrono::DateTime<chrono::Utc> = meta.modified()?.into();
    Ok(BackupInfo {
        id: id.to_owned(),
        size_bytes: meta.len(),
        created_at: created.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    })
}

async fn pending(dir: &Path) -> Option<String> {
    let raw = tokio::fs::read(marker_path(dir)).await.ok()?;
    let marker: Marker = serde_json::from_slice(&raw).ok()?;
    (valid_id(&marker.id) && is_file(&dir.join(&marker.id)).await).then_some(marker.id)
}

/// The ids that fall outside the newest `retention`. `ids` is newest first.
fn expired(ids: &[String], retention: usize) -> &[String] {
    ids.get(retention..).unwrap_or_default()
}

async fn number(state: &AppState, key: &str, default: i64) -> i64 {
    if let Some(raw) = state.settings_overrides.get(key) {
        raw.expose().trim().parse().unwrap_or(default)
    } else {
        db::settings::get_i64(&state.db, key)
            .await
            .ok()
            .flatten()
            .unwrap_or(default)
    }
}

async fn interval_hours(state: &AppState) -> i64 {
    number(state, INTERVAL_KEY, DEFAULT_INTERVAL_HOURS)
        .await
        .clamp(1, 8760)
}

async fn retention(state: &AppState) -> i64 {
    number(state, RETENTION_KEY, DEFAULT_RETENTION)
        .await
        .clamp(1, 100)
}

async fn prune(state: &AppState) -> io::Result<()> {
    let keep = retention(state).await as usize;
    let ids = list_ids(&state.backups_dir).await?;
    // The staged restore must survive until the next start.
    let staged = pending(&state.backups_dir).await;
    for id in expired(&ids, keep) {
        if staged.as_ref() == Some(id) {
            continue;
        }
        if let Err(error) = tokio::fs::remove_file(state.backups_dir.join(id)).await {
            tracing::warn!(%error, %id, "prune backup failed");
        }
    }
    remove_stale_partials(&state.backups_dir).await;
    Ok(())
}

/// Removes `.db.partial` files a crash left behind. The caller holds `LOCK`,
/// so none of them is being written.
async fn remove_stale_partials(dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("unseenarr-")
            && name.ends_with(".db.partial")
            && let Err(error) = tokio::fs::remove_file(entry.path()).await
        {
            tracing::warn!(%error, %name, "remove stale partial backup failed");
        }
    }
}

async fn create_locked(state: &AppState) -> Result<BackupInfo, Problem> {
    let dir = &state.backups_dir;
    tokio::fs::create_dir_all(dir).await.map_err(failed)?;
    let id = format!("unseenarr-{}.db", timestamp());
    let path = dir.join(&id);
    if tokio::fs::symlink_metadata(&path).await.is_ok() {
        return Err(Problem::conflict(
            "backup_exists",
            "A backup with this timestamp exists",
        ));
    }
    let partial = dir.join(format!("{id}.partial"));
    let _ = tokio::fs::remove_file(&partial).await;
    let written = match db::vacuum_into(&state.db, &partial).await {
        Ok(()) => tokio::fs::rename(&partial, &path).await.map_err(failed),
        Err(error) => Err(failed(error)),
    };
    if let Err(problem) = written {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(problem);
    }
    if let Err(error) = prune(state).await {
        tracing::warn!(%error, "prune backups failed");
    }
    info(dir, &id).await.map_err(failed)
}

/// Writes a new backup and prunes the old ones.
pub async fn create_backup(state: &AppState) -> Result<BackupInfo, Problem> {
    let _guard = LOCK.lock().await;
    create_locked(state).await
}

/// The scheduled run: skips while the newest backup is younger than the
/// interval, so a restart does not add a backup each time.
pub async fn run_scheduled(state: &AppState) -> Result<Option<u64>, String> {
    let _guard = LOCK.lock().await;
    let ids = list_ids(&state.backups_dir)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(newest) = ids.first()
        && let Ok(newest) = info(&state.backups_dir, newest).await
        && let Ok(created) = chrono::DateTime::parse_from_rfc3339(&newest.created_at)
    {
        let age = chrono::Utc::now().signed_duration_since(created);
        if age < chrono::Duration::hours(interval_hours(state).await) {
            return Ok(None);
        }
    }
    create_locked(state)
        .await
        .map(|_| None)
        .map_err(|problem| problem.title)
}

/// Swaps the staged backup in. Call before `db::connect`. A bad marker or a
/// failed restore that leaves the live database intact renames the marker
/// aside. A failure that leaves the live database incomplete keeps the marker
/// and returns an error, so the next start resumes the recovery.
pub async fn apply_pending_restore(data_dir: &Path) -> io::Result<()> {
    apply_pending_restore_with(data_dir, &mut Progress::default()).await
}

async fn apply_pending_restore_with(data_dir: &Path, progress: &mut Progress) -> io::Result<()> {
    let dir = data_dir.join("backups");
    remove_file_if_exists(&dir.join(format!("{APPLYING}.tmp"))).await;
    recover_applying_restore(data_dir, &dir, progress).await?;
    let marker = marker_path(&dir);
    let metadata = match tokio::fs::metadata(&marker).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            tracing::error!(%error, "read restore marker metadata");
            return Ok(());
        }
    };
    if metadata.len() > MAX_MARKER_SIZE {
        tracing::error!(size = metadata.len(), "restore marker exceeds size limit");
        if let Err(error) = tokio::fs::remove_file(&marker).await {
            tracing::error!(%error, "remove oversized restore marker");
        }
        return Ok(());
    }
    let raw = match tokio::fs::read(&marker).await {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            tracing::error!(%error, "read restore marker");
            return Ok(());
        }
    };
    // Two phases: the marker changes name before the swap, so a marker that
    // cannot be removed afterwards never replays the restore at a later start.
    let applying = applying_path(&dir);
    if let Err(error) = tokio::fs::rename(&marker, &applying).await {
        tracing::error!(%error, "rename restore marker, keeping the current database");
        return Ok(());
    }
    progress.tick();
    match restore(data_dir, &dir, &raw, progress).await {
        Ok(id) => {
            if let Err(error) = tokio::fs::remove_file(&applying).await {
                tracing::warn!(%error, "remove applied restore marker");
            }
            progress.tick();
            tracing::info!(%id, "database restored from backup");
        }
        Err(failure) if failure.live_intact => {
            tracing::error!(%failure, "restore from backup failed, keeping the current database");
            fail_applying(&dir).await;
        }
        Err(failure) => {
            tracing::error!(%failure, "restore failed and the live set is incomplete");
            return Err(failure.error);
        }
    }
    Ok(())
}

async fn recover_applying_restore(
    data_dir: &Path,
    dir: &Path,
    progress: &mut Progress,
) -> io::Result<()> {
    let applying = applying_path(dir);
    if !is_file(&applying).await {
        return Ok(());
    }
    remove_file_if_exists(&dir.join(format!("{APPLYING}.tmp"))).await;
    let state = tokio::fs::read(&applying)
        .await
        .ok()
        .and_then(|raw| serde_json::from_slice::<Applying>(&raw).ok())
        .unwrap_or_default();
    let staged = staged_path(data_dir);
    remove_sidecars(&staged_copy_path(data_dir)).await;
    remove_file_if_exists(&staged_copy_path(data_dir)).await;
    progress.tick();
    remove_sidecars(&staged).await;
    progress.tick();
    let staged_ok = is_file(&staged).await && db::check_file(&staged).await.is_ok_and(|ok| ok);
    progress.tick();
    remove_sidecars(&staged).await;
    if !staged_ok {
        remove_file_if_exists(&staged).await;
    }
    match state.stamp.as_deref() {
        Some(stamp) => {
            recover_stamped(
                data_dir, dir, &applying, &staged, stamp, staged_ok, progress,
            )
            .await
        }
        None => recover_unstamped(data_dir, dir, &applying, &staged, staged_ok, progress).await,
    }
}

async fn recover_stamped(
    data_dir: &Path,
    dir: &Path,
    applying: &Path,
    staged: &Path,
    stamp: &str,
    staged_ok: bool,
    progress: &mut Progress,
) -> io::Result<()> {
    let live = data_dir.join(DB_FILE);
    let safety_main = safety_path(dir, stamp, "");
    let live_exists = is_file(&live).await;
    if live_exists && is_file(&safety_main).await {
        // The swap finished before the marker was removed. The live file is
        // the restored database and the safety copy is the old set.
        discard_staging(data_dir).await;
        progress.tick();
        tokio::fs::remove_file(applying).await?;
        return Ok(());
    }
    if live_exists {
        if staged_ok {
            swap_in_with(data_dir, dir, staged, stamp, progress)
                .await
                .map_err(|failure| failure.error)?;
            tokio::fs::remove_file(applying).await?;
        } else {
            discard_staging(data_dir).await;
            progress.tick();
            roll_back_safety(data_dir, dir, stamp, progress).await?;
            fail_applying(dir).await;
            progress.tick();
        }
        return Ok(());
    }
    if staged_ok {
        // Move any sidecar still beside the missing main file into the same
        // safety group, so the old set stays paired, then install the copy.
        set_aside(data_dir, dir, stamp, progress)
            .await
            .map_err(|failure| failure.error)?;
        rename_step(staged, &live, progress).await?;
        progress.tick();
        sync_dir(data_dir).await;
        tokio::fs::remove_file(applying).await?;
    } else {
        discard_staging(data_dir).await;
        progress.tick();
        roll_back_safety(data_dir, dir, stamp, progress).await?;
        if !is_file(&live).await {
            return Err(io::Error::other(
                "no database available to recover interrupted restore",
            ));
        }
        fail_applying(dir).await;
        progress.tick();
    }
    Ok(())
}

async fn recover_unstamped(
    data_dir: &Path,
    dir: &Path,
    applying: &Path,
    staged: &Path,
    staged_ok: bool,
    progress: &mut Progress,
) -> io::Result<()> {
    let live = data_dir.join(DB_FILE);
    if is_file(&live).await {
        // Sidecars without their safety main file mean a rollback moved the
        // old main file back and stopped before its sidecars.
        if let Some(stamp) = orphan_safety_stamp(dir).await? {
            write_applying(dir, &stamp).await?;
            progress.tick();
            if staged_ok {
                swap_in_with(data_dir, dir, staged, &stamp, progress)
                    .await
                    .map_err(|failure| failure.error)?;
                tokio::fs::remove_file(applying).await?;
            } else {
                discard_staging(data_dir).await;
                progress.tick();
                roll_back_safety(data_dir, dir, &stamp, progress).await?;
                fail_applying(dir).await;
                progress.tick();
            }
            return Ok(());
        }
        if staged_ok {
            let stamp = timestamp();
            write_applying(dir, &stamp).await?;
            progress.tick();
            swap_in_with(data_dir, dir, staged, &stamp, progress)
                .await
                .map_err(|failure| failure.error)?;
            tokio::fs::remove_file(applying).await?;
        } else {
            discard_staging(data_dir).await;
            progress.tick();
            fail_applying(dir).await;
            progress.tick();
        }
        return Ok(());
    }
    // The live database is missing. This can come from a build whose swap
    // moved the main file first; put any sidecar left live into the newest
    // safety group before the restored file is installed.
    if staged_ok {
        let stamp = match latest_safety_stamp(dir).await? {
            Some(stamp) => stamp,
            None => timestamp(),
        };
        write_applying(dir, &stamp).await?;
        progress.tick();
        set_aside(data_dir, dir, &stamp, progress)
            .await
            .map_err(|failure| failure.error)?;
        rename_step(staged, &live, progress).await?;
        progress.tick();
        sync_dir(data_dir).await;
        tokio::fs::remove_file(applying).await?;
        Ok(())
    } else {
        discard_staging(data_dir).await;
        progress.tick();
        if let Some(stamp) = latest_safety_stamp(dir).await? {
            write_applying(dir, &stamp).await?;
            progress.tick();
            roll_back_safety(data_dir, dir, &stamp, progress).await?;
        }
        if !is_file(&live).await {
            return Err(io::Error::other(
                "no database available to recover interrupted restore",
            ));
        }
        fail_applying(dir).await;
        progress.tick();
        Ok(())
    }
}

async fn orphan_safety_stamp(dir: &Path) -> io::Result<Option<String>> {
    use std::collections::BTreeSet;

    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut stamps = BTreeSet::new();
    while let Some(entry) = entries.next_entry().await? {
        if !entry.file_type().await.is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(SAFETY_PREFIX) else {
            continue;
        };
        for suffix in SIDECARS.iter().filter(|suffix| !suffix.is_empty()) {
            if let Some(stamp) = rest.strip_suffix(suffix)
                && !stamp.is_empty()
            {
                stamps.insert(stamp.to_owned());
            }
        }
    }
    for stamp in stamps.iter().rev() {
        if !is_file(&safety_path(dir, stamp, "")).await {
            return Ok(Some(stamp.clone()));
        }
    }
    Ok(None)
}

async fn latest_safety_stamp(dir: &Path) -> io::Result<Option<String>> {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut stamps = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        if !entry.file_type().await.is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(SAFETY_PREFIX) else {
            continue;
        };
        if !rest.is_empty()
            && !SIDECARS
                .iter()
                .any(|suffix| !suffix.is_empty() && rest.ends_with(suffix))
        {
            stamps.push(rest.to_owned());
        }
    }
    stamps.sort_unstable();
    Ok(stamps.pop())
}

async fn restore(
    data_dir: &Path,
    dir: &Path,
    raw: &[u8],
    progress: &mut Progress,
) -> Result<String, RestoreFailure> {
    let marker: Marker = serde_json::from_slice(raw)
        .map_err(|error| RestoreFailure::intact(io::Error::other(error)))?;
    if !valid_id(&marker.id) {
        return Err(RestoreFailure::intact(io::Error::other(
            "the marker holds an invalid backup id",
        )));
    }
    let candidate = dir.join(&marker.id);
    if !is_file(&candidate).await {
        return Err(RestoreFailure::intact(io::Error::other(
            "the backup file is missing",
        )));
    }
    if let Ok(version) = db::file_schema_version(&candidate).await
        && version > db::current_schema_version()
    {
        return Err(RestoreFailure::intact(io::Error::other(
            "the backup is from a newer schema version",
        )));
    }
    if !db::check_file(&candidate).await.is_ok_and(|ok| ok) {
        return Err(RestoreFailure::intact(io::Error::other(
            "the backup fails its integrity check",
        )));
    }
    let staged = stage_copy(&candidate, data_dir, progress)
        .await
        .map_err(RestoreFailure::intact)?;
    let stamp = timestamp();
    if let Err(error) = write_applying(dir, &stamp).await {
        discard_staging(data_dir).await;
        return Err(RestoreFailure::intact(error));
    }
    progress.tick();
    match swap_in_with(data_dir, dir, &staged, &stamp, progress).await {
        Ok(()) => Ok(marker.id),
        Err(failure) => {
            if failure.live_intact {
                discard_staging(data_dir).await;
            }
            Err(failure)
        }
    }
}

/// Copies the backup to a temporary file, syncs it, checks it, and only then
/// renames it to the staged name. A stop during the copy leaves the partial
/// temporary file, which recovery discards.
async fn stage_copy(
    candidate: &Path,
    data_dir: &Path,
    progress: &mut Progress,
) -> io::Result<PathBuf> {
    let staged = staged_path(data_dir);
    let copy = staged_copy_path(data_dir);
    discard_staging(data_dir).await;
    let copied = async {
        let mut source = tokio::fs::File::open(candidate).await?;
        let mut destination = tokio::fs::File::create(&copy).await?;
        tokio::io::copy(&mut source, &mut destination).await?;
        destination.sync_all().await?;
        Ok::<(), io::Error>(())
    }
    .await;
    if let Err(error) = copied {
        discard_staging(data_dir).await;
        return Err(error);
    }
    progress.tick();
    if !db::check_file(&copy).await.is_ok_and(|ok| ok) {
        discard_staging(data_dir).await;
        return Err(io::Error::other(
            "the staged restore copy fails its integrity check",
        ));
    }
    remove_sidecars(&copy).await;
    if let Err(error) = tokio::fs::rename(&copy, &staged).await {
        discard_staging(data_dir).await;
        return Err(error);
    }
    remove_sidecars(&staged).await;
    sync_dir(data_dir).await;
    progress.tick();
    Ok(staged)
}

async fn write_applying(dir: &Path, stamp: &str) -> io::Result<()> {
    let path = applying_path(dir);
    let temp = dir.join(format!("{APPLYING}.tmp"));
    let body = serde_json::to_vec(&Applying {
        stamp: Some(stamp.to_owned()),
    })
    .map_err(io::Error::other)?;
    let mut file = tokio::fs::File::create(&temp).await?;
    file.write_all(&body).await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&temp, &path).await?;
    sync_dir(dir).await;
    Ok(())
}

/// Moves the live database and its sidecars into `dir` as
/// `unseenarr.db.before-restore-<stamp><suffix>`. Returns the moves made. A
/// failed move puts the earlier ones back.
async fn set_aside(
    data_dir: &Path,
    dir: &Path,
    stamp: &str,
    progress: &mut Progress,
) -> Result<Vec<(PathBuf, PathBuf)>, RestoreFailure> {
    let mut moved = Vec::new();
    for suffix in MOVE_ORDER {
        let from = data_dir.join(format!("{DB_FILE}{suffix}"));
        let to = safety_path(dir, stamp, suffix);
        match rename_step(&from, &to, progress).await {
            Ok(()) => {
                moved.push((from, to));
                progress.tick();
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(roll_back_failure(data_dir, dir, &moved, error, progress).await);
            }
        }
    }
    sync_dir(data_dir).await;
    sync_dir(dir).await;
    Ok(moved)
}

async fn roll_back_failure(
    data_dir: &Path,
    dir: &Path,
    moved: &[(PathBuf, PathBuf)],
    error: io::Error,
    progress: &mut Progress,
) -> RestoreFailure {
    match roll_back(data_dir, dir, moved, progress).await {
        Ok(()) if is_file(&data_dir.join(DB_FILE)).await => RestoreFailure::intact(error),
        Ok(()) => RestoreFailure::incomplete(io::Error::other(format!(
            "{error}; the live database is missing after rollback"
        ))),
        Err(rollback) => RestoreFailure::incomplete(io::Error::other(format!(
            "{error}; rollback failed: {rollback}"
        ))),
    }
}

/// Undoes [`set_aside`], sidecars before the main file.
async fn roll_back(
    data_dir: &Path,
    dir: &Path,
    moved: &[(PathBuf, PathBuf)],
    progress: &mut Progress,
) -> io::Result<()> {
    let mut failure = None;
    for (from, to) in moved {
        match rename_step(to, from, progress).await {
            Ok(()) => progress.tick(),
            Err(error) => {
                tracing::error!(%error, path = %from.display(), "put the database file back failed");
                if failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    }
    sync_dir(data_dir).await;
    sync_dir(dir).await;
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Restores the safety files of `stamp` to the live names, sidecars before
/// the main file.
async fn roll_back_safety(
    data_dir: &Path,
    dir: &Path,
    stamp: &str,
    progress: &mut Progress,
) -> io::Result<()> {
    for suffix in MOVE_ORDER {
        let from = safety_path(dir, stamp, suffix);
        let to = data_dir.join(format!("{DB_FILE}{suffix}"));
        match rename_step(&from, &to, progress).await {
            Ok(()) => progress.tick(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    sync_dir(data_dir).await;
    sync_dir(dir).await;
    Ok(())
}

/// Sets the live database aside, then renames `staged` into its place. A
/// failure leaves the live database, WAL included, where it was.
async fn swap_in_with(
    data_dir: &Path,
    dir: &Path,
    staged: &Path,
    stamp: &str,
    progress: &mut Progress,
) -> Result<(), RestoreFailure> {
    let moved = set_aside(data_dir, dir, stamp, progress).await?;
    if let Err(error) = rename_step(staged, &data_dir.join(DB_FILE), progress).await {
        return Err(roll_back_failure(data_dir, dir, &moved, error, progress).await);
    }
    sync_dir(data_dir).await;
    progress.tick();
    Ok(())
}

/// The backups, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/backups",
    operation_id = "list_backups",
    tag = "system",
    responses(
        (status = 200, description = "The backups", body = BackupList),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list(
    _: Require<SystemBackup>,
    State(state): State<AppState>,
) -> Result<Json<BackupList>, Problem> {
    let dir = &state.backups_dir;
    let mut items = Vec::new();
    for id in list_ids(dir).await.map_err(failed)? {
        if let Ok(item) = info(dir, &id).await {
            items.push(item);
        }
    }
    Ok(Json(BackupList {
        items,
        pending_restore: pending(dir).await,
    }))
}

/// Takes a backup now.
#[utoipa::path(
    post,
    path = "/api/v1/backups",
    operation_id = "create_backup",
    tag = "system",
    responses(
        (status = 201, description = "The new backup", body = BackupInfo),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "A backup with this timestamp exists", body = Problem),
    )
)]
pub async fn create(
    caller: Require<SystemBackup>,
    State(state): State<AppState>,
    ip: ClientIp,
) -> Result<(StatusCode, Json<BackupInfo>), Problem> {
    let created = create_backup(&state).await?;
    let event = Event::new("backup.created").target("backup", &created.id);
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Downloads a backup file.
#[utoipa::path(
    get,
    path = "/api/v1/backups/{id}",
    operation_id = "download_backup",
    tag = "system",
    params(("id" = String, Path, description = "Backup file name (`unseenarr-<timestamp>.db`)")),
    responses(
        (status = 200, description = "The backup file", content_type = "application/octet-stream", body = Vec<u8>),
        (status = 400, description = "Invalid backup id", body = Problem),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "Backup not found", body = Problem),
    )
)]
pub async fn download(
    _: Require<SystemBackup>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, Problem> {
    if !valid_id(&id) {
        return Err(invalid());
    }
    let path = state.backups_dir.join(&id);
    if !is_file(&path).await {
        return Err(Problem::not_found());
    }
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Problem::not_found());
        }
        Err(error) => return Err(failed(error)),
    };
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{id}\""))
        .map_err(|_| Problem::internal())?;
    Ok((
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}

/// Deletes a backup.
#[utoipa::path(
    delete,
    path = "/api/v1/backups/{id}",
    operation_id = "delete_backup",
    tag = "system",
    params(("id" = String, Path, description = "Backup file name")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "Invalid backup id", body = Problem),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "Backup not found", body = Problem),
    )
)]
pub async fn delete(
    caller: Require<SystemBackup>,
    State(state): State<AppState>,
    ip: ClientIp,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, Problem> {
    if !valid_id(&id) {
        return Err(invalid());
    }
    let _guard = LOCK.lock().await;
    let dir = &state.backups_dir;
    let path = dir.join(&id);
    if !is_file(&path).await {
        return Err(Problem::not_found());
    }
    tokio::fs::remove_file(&path).await.map_err(failed)?;
    if let Some(staged) = tokio::fs::read(marker_path(dir))
        .await
        .ok()
        .and_then(|raw| serde_json::from_slice::<Marker>(&raw).ok())
        && staged.id == id
    {
        let _ = tokio::fs::remove_file(marker_path(dir)).await;
    }
    let event = Event::new("backup.deleted").target("backup", &id);
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Stages a restore from a backup. The restore happens at the next start.
/// The start moves the current database aside as a safety copy first.
#[utoipa::path(
    post,
    path = "/api/v1/backups/{id}/restore",
    operation_id = "restore_backup",
    tag = "system",
    params(("id" = String, Path, description = "Backup file name")),
    responses(
        (status = 202, description = "The restore is staged for the next start", body = BackupInfo),
        (status = 400, description = "Invalid backup id", body = Problem),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "Backup not found", body = Problem),
        (status = 422, description = "The backup fails its integrity check", body = Problem),
    )
)]
pub async fn restore_backup(
    caller: Require<SystemBackup>,
    State(state): State<AppState>,
    ip: ClientIp,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<BackupInfo>), Problem> {
    if !valid_id(&id) {
        return Err(invalid());
    }
    let _guard = LOCK.lock().await;
    let dir = &state.backups_dir;
    if !is_file(&dir.join(&id)).await {
        return Err(Problem::not_found());
    }
    if let Ok(version) = db::file_schema_version(&dir.join(&id)).await
        && version > db::current_schema_version()
    {
        return Err(Problem::validation(
            "id",
            "is from a newer Unseenarr schema version",
        ));
    }
    if !db::check_file(&dir.join(&id)).await.is_ok_and(|ok| ok) {
        return Err(Problem::validation(
            "id",
            "is not a valid Unseenarr database backup",
        ));
    }
    let staged = dir.join(format!("{MARKER}.tmp"));
    let body = serde_json::to_vec(&Marker { id: id.clone() }).map_err(failed)?;
    tokio::fs::write(&staged, body).await.map_err(failed)?;
    tokio::fs::rename(&staged, marker_path(dir))
        .await
        .map_err(failed)?;
    let event = Event::new("backup.restore_staged").target("backup", &id);
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    let item = info(dir, &id).await.map_err(failed)?;
    Ok((StatusCode::ACCEPTED, Json(item)))
}

const FIELDS: [(&str, &str); 2] = [
    ("intervalHours", INTERVAL_KEY),
    ("retention", RETENTION_KEY),
];

async fn current(state: &AppState) -> BackupSettings {
    BackupSettings {
        interval_hours: interval_hours(state).await,
        retention: retention(state).await,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    }
}

fn overridden(key: &str) -> Problem {
    let mut problem = Problem::conflict("setting_overridden", "The environment sets this setting");
    problem.detail = Some(format!(
        "Change {} in the environment instead.",
        db::settings::Overrides::var_name(key)
    ));
    problem
}

/// The backup settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/backup",
    operation_id = "get_backup_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = BackupSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Json<BackupSettings> {
    Json(current(&state).await)
}

/// Changes the backup settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/backup",
    operation_id = "update_backup_settings",
    tag = "settings",
    request_body = BackupSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = BackupSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<BackupSettingsPatch>,
) -> Result<Json<BackupSettings>, Problem> {
    let sent = [body.interval_hours, body.retention];
    let ranges = [(1, 8760), (1, 100)];
    for (((field, key), value), (low, high)) in FIELDS.iter().zip(sent).zip(ranges) {
        let Some(value) = value else { continue };
        if state.settings_overrides.contains(key) {
            return Err(overridden(key));
        }
        if !(low..=high).contains(&value) {
            return Err(Problem::validation(
                field,
                &format!("must be between {low} and {high}"),
            ));
        }
    }

    let before = current(&state).await;
    if let Some(value) = body.interval_hours {
        db::settings::set_i64(&state.db, INTERVAL_KEY, value)
            .await
            .map_err(failed)?;
        state.reschedule_tasks();
    }
    if let Some(value) = body.retention {
        db::settings::set_i64(&state.db, RETENTION_KEY, value)
            .await
            .map_err(failed)?;
    }
    let after = current(&state).await;

    let changes = Changes::new()
        .field("intervalHours", before.interval_hours, after.interval_hours)
        .field("retention", before.retention, after.retention);
    let event = Event::new("setting.updated")
        .target("setting", "backup")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::*;

    #[test]
    fn ids_are_validated_strictly() {
        assert!(valid_id("unseenarr-2026-11-30T12-34-56-123Z.db"));
        for bad in [
            "",
            "..",
            "unseenarr-2026-11-30T12-34-56-123Z.db.partial",
            "unseenarr-2026-11-30T12-34-56-123Z.db/../x",
            "../unseenarr-2026-11-30T12-34-56-123Z.db",
            "unseenarr-2026-11-30T12-34-56-12Z.db",
            "unseenarr-2026-11-30T12:34:56-123Z.db",
            "pre-restore-2026-11-30T12-34-56-123Z.db",
            "restore-pending.json",
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(valid_id(&format!("unseenarr-{}.db", timestamp())));
    }

    #[test]
    fn expired_returns_everything_past_the_newest() {
        let ids: Vec<String> = ["c", "b", "a"].map(String::from).to_vec();
        assert_eq!(expired(&ids, 1), ["b", "a"]);
        assert!(expired(&ids, 3).is_empty());
        assert!(expired(&ids, 9).is_empty());
    }

    #[tokio::test]
    async fn list_ids_sorts_newest_first_and_skips_other_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "unseenarr-2026-11-30T12-00-00-000Z.db",
            "unseenarr-2026-11-30T13-00-00-000Z.db",
            "pre-restore-2026-11-30T14-00-00-000Z.db",
            "unseenarr-2026-11-30T15-00-00-000Z.db.partial",
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        assert_eq!(
            list_ids(dir.path()).await.unwrap(),
            [
                "unseenarr-2026-11-30T13-00-00-000Z.db",
                "unseenarr-2026-11-30T12-00-00-000Z.db"
            ]
        );
    }

    fn live_set(data: &Path) {
        for suffix in SIDECARS {
            std::fs::write(data.join(format!("{DB_FILE}{suffix}")), suffix).unwrap();
        }
    }

    async fn phase(dir: &Path) -> Option<String> {
        let inspect = tempfile::tempdir().unwrap();
        for suffix in SIDECARS {
            let source = dir.join(format!("{DB_FILE}{suffix}"));
            if source.is_file() {
                std::fs::copy(&source, inspect.path().join(format!("{DB_FILE}{suffix}"))).unwrap();
            }
        }
        let db = db::connect(inspect.path()).await.unwrap();
        let value = db::settings::get_string(&db, "test.restore").await.unwrap();
        db.close().await.unwrap();
        value
    }

    async fn safety_phase(backups: &Path, stamp: &str) -> Option<String> {
        let inspect = tempfile::tempdir().unwrap();
        for suffix in SIDECARS {
            let source = safety_path(backups, stamp, suffix);
            if source.is_file() {
                std::fs::copy(&source, inspect.path().join(format!("{DB_FILE}{suffix}"))).unwrap();
            }
        }
        let db = db::connect(inspect.path()).await.unwrap();
        let value = db::settings::get_string(&db, "test.restore").await.unwrap();
        db.close().await.unwrap();
        value
    }

    /// Builds a live database whose latest commits are still in the WAL.
    async fn old_live_database(data: &Path, value: &str) -> bool {
        let (db, live_dir) = db::testing::temp_db().await;
        db::settings::set_string(&db, "test.restore", value)
            .await
            .unwrap();
        let mut had_wal = false;
        for suffix in SIDECARS {
            let source = live_dir.path().join(format!("{DB_FILE}{suffix}"));
            if source.is_file() {
                std::fs::copy(&source, data.join(format!("{DB_FILE}{suffix}"))).unwrap();
                if suffix == "-wal" {
                    had_wal = true;
                }
            }
        }
        db.close().await.unwrap();
        had_wal
    }

    async fn restored_backup(data: &Path, value: &str) -> String {
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let (db, _source) = db::testing::temp_db().await;
        db::settings::set_string(&db, "test.restore", value)
            .await
            .unwrap();
        let id = "unseenarr-2026-11-30T12-34-56-123Z.db";
        db::vacuum_into(&db, &backups.join(id)).await.unwrap();
        db.close().await.unwrap();
        id.to_owned()
    }

    async fn assert_recovered(data: &Path) -> String {
        let backups = data.join("backups");
        let live = data.join(DB_FILE);
        assert!(
            db::check_file(&live).await.unwrap(),
            "live database is broken"
        );
        let value = phase(data).await.expect("live database has the test value");
        assert!(
            !staged_path(data).exists()
                && !staged_copy_path(data).exists()
                && !applying_path(&backups).exists(),
            "restore files left behind"
        );
        match value.as_str() {
            "restored" => {
                for suffix in ["-wal", "-shm", "-journal"] {
                    assert!(
                        !data.join(format!("{DB_FILE}{suffix}")).exists(),
                        "old {suffix} stayed beside the restored database"
                    );
                }
                let stamp = latest_safety_stamp(&backups)
                    .await
                    .unwrap()
                    .expect("the old database safety copy");
                assert!(
                    safety_path(&backups, &stamp, "-wal").is_file(),
                    "old WAL missing from the safety copy"
                );
                assert!(
                    safety_path(&backups, &stamp, "-shm").is_file(),
                    "old SHM missing from the safety copy"
                );
                assert_eq!(safety_phase(&backups, &stamp).await.as_deref(), Some("old"));
            }
            "old" => {
                assert!(
                    data.join(format!("{DB_FILE}-wal")).is_file(),
                    "old WAL missing beside the old database"
                );
                assert!(
                    data.join(format!("{DB_FILE}-shm")).is_file(),
                    "old SHM missing beside the old database"
                );
            }
            other => panic!("unexpected live value {other}"),
        }
        value
    }

    #[tokio::test]
    async fn recovers_applying_marker_when_live_database_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let dir = data.join("backups");
        std::fs::create_dir_all(&dir).unwrap();
        let (db, _source) = db::testing::temp_db().await;
        db::settings::set_string(&db, "test.restore", "restored")
            .await
            .unwrap();
        db::vacuum_into(&db, &staged_path(data)).await.unwrap();
        db.close().await.unwrap();
        std::fs::write(applying_path(&dir), b"{}").unwrap();

        recover_applying_restore(data, &dir, &mut Progress::default())
            .await
            .unwrap();

        assert!(db::check_file(&data.join(DB_FILE)).await.unwrap());
        assert_eq!(phase(data).await.as_deref(), Some("restored"));
        assert!(!staged_path(data).exists());
        assert!(!applying_path(&dir).exists());
    }

    #[tokio::test]
    async fn recovers_applying_marker_with_live_and_staged_databases() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let dir = data.join("backups");
        std::fs::create_dir_all(&dir).unwrap();
        let (old_db, old_dir) = db::testing::temp_db().await;
        db::settings::set_string(&old_db, "test.restore", "old")
            .await
            .unwrap();
        old_db.close().await.unwrap();
        std::fs::copy(old_dir.path().join(DB_FILE), data.join(DB_FILE)).unwrap();
        let (new_db, _source) = db::testing::temp_db().await;
        db::settings::set_string(&new_db, "test.restore", "restored")
            .await
            .unwrap();
        db::vacuum_into(&new_db, &staged_path(data)).await.unwrap();
        new_db.close().await.unwrap();
        std::fs::write(applying_path(&dir), b"{}").unwrap();

        recover_applying_restore(data, &dir, &mut Progress::default())
            .await
            .unwrap();

        assert!(db::check_file(&data.join(DB_FILE)).await.unwrap());
        assert_eq!(phase(data).await.as_deref(), Some("restored"));
        assert!(!staged_path(data).exists());
        assert!(!applying_path(&dir).exists());
        let stamp = latest_safety_stamp(&dir)
            .await
            .unwrap()
            .expect("a safety copy of the old database");
        assert_eq!(safety_phase(&dir, &stamp).await.as_deref(), Some("old"));
    }

    /// A stop during the copy leaves a temporary file. The next start discards
    /// it and keeps the current database.
    #[tokio::test]
    async fn an_interrupted_copy_discards_the_partial_copy_and_keeps_the_database() {
        let (db, root) = db::testing::temp_db().await;
        let data = root.path();
        db::settings::set_string(&db, "test.restore", "old")
            .await
            .unwrap();
        db.close().await.unwrap();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let temp = staged_copy_path(data);
        std::fs::write(&temp, b"SQLite format 3\0partial").unwrap();
        std::fs::write(applying_path(&backups), b"{}").unwrap();

        apply_pending_restore(data).await.unwrap();

        assert!(db::check_file(&data.join(DB_FILE)).await.unwrap());
        assert_eq!(phase(data).await.as_deref(), Some("old"));
        assert!(!temp.exists());
        assert!(!applying_path(&backups).exists());
    }

    /// Review repro: a crash while the backup is copied leaves a short
    /// `.restoring` file. The next start must keep a usable database.
    #[tokio::test]
    async fn repro_interrupted_copy_keeps_a_usable_database() {
        let (db, dir) = db::testing::temp_db().await;
        let data = dir.path();
        db.close().await.unwrap();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let live = data.join(DB_FILE);
        assert!(db::check_file(&live).await.unwrap());
        let bytes = std::fs::read(&live).unwrap();
        std::fs::write(
            data.join(format!("{DB_FILE}.restoring")),
            &bytes[..bytes.len() / 2],
        )
        .unwrap();
        std::fs::write(backups.join("restore-pending.applying"), b"{}").unwrap();

        apply_pending_restore(data).await.unwrap();

        assert!(
            db::check_file(&live).await.is_ok_and(|ok| ok),
            "the live database was replaced by a partial copy"
        );
    }

    /// Stops the restore at every filesystem step, then starts again. Each
    /// start must leave either the old or the restored database complete, with
    /// the old WAL paired with the old database and no old sidecar beside the
    /// restored one.
    #[tokio::test]
    async fn a_stop_after_every_restore_step_leaves_a_complete_database() {
        let mut old_seen = false;
        let mut restored_seen = false;
        for stop in 1..=20 {
            let root = tempfile::tempdir().unwrap();
            let data = root.path();
            assert!(
                old_live_database(data, "old").await,
                "the old live set needs a WAL"
            );
            let id = restored_backup(data, "restored").await;
            let backups = data.join("backups");
            std::fs::write(
                marker_path(&backups),
                serde_json::json!({ "id": id }).to_string(),
            )
            .unwrap();
            let mut progress = Progress {
                stop_after: Some(stop),
                ..Default::default()
            };
            let result =
                std::panic::AssertUnwindSafe(apply_pending_restore_with(data, &mut progress))
                    .catch_unwind()
                    .await;
            match result {
                Ok(Ok(())) => {
                    assert_eq!(assert_recovered(data).await, "restored");
                    assert!(old_seen, "no restart kept the old database");
                    assert!(restored_seen, "no restart installed the restored database");
                    return;
                }
                Ok(Err(error)) => panic!("restore failed at stop {stop}: {error}"),
                Err(_) => {}
            }
            apply_pending_restore(data).await.unwrap();
            match assert_recovered(data).await.as_str() {
                "old" => old_seen = true,
                "restored" => restored_seen = true,
                other => panic!("unexpected value {other}"),
            }
        }
        panic!("restore stop loop did not finish");
    }

    #[tokio::test]
    async fn oversized_restore_marker_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let dir = data.join("backups");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(marker_path(&dir), vec![b'x'; MAX_MARKER_SIZE as usize + 1]).unwrap();

        apply_pending_restore(data).await.unwrap();

        assert!(!marker_path(&dir).exists());
    }

    #[tokio::test]
    async fn a_newer_schema_backup_is_not_applied() {
        use sea_orm::{ConnectionTrait, Statement};

        let (db, dir) = db::testing::temp_db().await;
        let data = dir.path();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        // A backup from a newer build: a recorded migration this build does
        // not know. The copy carries the record inside itself.
        db.execute_raw(Statement::from_string(
            db.get_database_backend(),
            "INSERT INTO seaql_migrations (version, applied_at) \
             VALUES ('m9999_from_the_future', 0)",
        ))
        .await
        .unwrap();
        let id = "unseenarr-2026-11-30T12-34-56-123Z.db";
        db::vacuum_into(&db, &backups.join(id)).await.unwrap();
        std::fs::write(
            marker_path(&backups),
            serde_json::json!({ "id": id }).to_string(),
        )
        .unwrap();
        db.close().await.unwrap();
        let live = std::fs::read(data.join(DB_FILE)).unwrap();

        apply_pending_restore(data).await.unwrap();

        assert!(!marker_path(&backups).exists());
        let failed = std::fs::read_dir(&backups)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .any(|name| name.starts_with("restore-pending.failed-"));
        assert!(failed);
        // The live database is untouched and no safety copy was made.
        assert_eq!(std::fs::read(data.join(DB_FILE)).unwrap(), live);
        assert!(
            !std::fs::read_dir(&backups)
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{DB_FILE}.before-restore-")))
        );
    }

    #[tokio::test]
    async fn swap_in_keeps_the_old_set_beside_the_new_database() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let dir = data.join("backups");
        std::fs::create_dir_all(&dir).unwrap();
        live_set(data);
        let staged = data.join(format!("{DB_FILE}.restoring"));
        std::fs::write(&staged, "new").unwrap();

        swap_in_with(data, &dir, &staged, "T", &mut Progress::default())
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(data.join(DB_FILE)).unwrap(), "new");
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!data.join(format!("{DB_FILE}{suffix}")).exists());
        }
        for suffix in SIDECARS {
            let aside = dir.join(format!("{DB_FILE}.before-restore-T{suffix}"));
            assert_eq!(std::fs::read_to_string(aside).unwrap(), suffix);
        }
    }

    #[tokio::test]
    async fn a_failed_final_rename_puts_the_live_set_back() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let dir = data.join("backups");
        std::fs::create_dir_all(&dir).unwrap();
        live_set(data);
        // The staged file is missing, so the final rename fails.
        let missing = data.join("missing.restoring");

        assert!(
            swap_in_with(data, &dir, &missing, "T", &mut Progress::default())
                .await
                .is_err()
        );

        for suffix in SIDECARS {
            let live = data.join(format!("{DB_FILE}{suffix}"));
            assert_eq!(std::fs::read_to_string(live).unwrap(), suffix);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    async fn legacy_interrupted_restore(data: &Path, stamp: &str, staged: bool) {
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        assert!(
            old_live_database(data, "old").await,
            "the old live set needs a WAL"
        );
        std::fs::write(data.join(format!("{DB_FILE}-journal")), b"").unwrap();
        let id = restored_backup(data, "restored").await;
        std::fs::rename(data.join(DB_FILE), safety_path(&backups, stamp, "")).unwrap();
        if staged {
            std::fs::copy(backups.join(&id), staged_path(data)).unwrap();
        } else {
            std::fs::write(staged_path(data), b"SQLite format 3\0partial").unwrap();
        }
        std::fs::write(
            applying_path(&backups),
            serde_json::json!({ "id": id }).to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn recovers_legacy_state_with_main_in_safety_and_sidecars_live() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let stamp = "2026-11-30T12-30-00-000Z";
        legacy_interrupted_restore(data, stamp, true).await;
        let backups = data.join("backups");

        apply_pending_restore(data).await.unwrap();

        assert_eq!(assert_recovered(data).await, "restored");
        assert!(safety_path(&backups, stamp, "-journal").is_file());
        assert!(!data.join(format!("{DB_FILE}-journal")).exists());
    }

    #[tokio::test]
    async fn recovers_legacy_state_without_a_valid_staged_copy_by_rolling_back() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let stamp = "2026-11-30T12-30-00-000Z";
        legacy_interrupted_restore(data, stamp, false).await;

        apply_pending_restore(data).await.unwrap();

        assert_eq!(assert_recovered(data).await, "old");
        assert!(data.join(format!("{DB_FILE}-journal")).is_file());
    }

    #[tokio::test]
    async fn recovers_reverse_state_with_main_live_and_sidecars_in_safety() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        assert!(old_live_database(data, "old").await);
        std::fs::write(data.join(format!("{DB_FILE}-journal")), b"").unwrap();
        let stamp = "2026-11-30T12-30-00-000Z";
        for suffix in ["-wal", "-shm", "-journal"] {
            std::fs::rename(
                data.join(format!("{DB_FILE}{suffix}")),
                safety_path(&backups, stamp, suffix),
            )
            .unwrap();
        }
        std::fs::write(applying_path(&backups), b"{}").unwrap();

        apply_pending_restore(data).await.unwrap();

        assert_eq!(assert_recovered(data).await, "old");
        assert!(data.join(format!("{DB_FILE}-journal")).is_file());
        assert!(!safety_path(&backups, stamp, "-wal").exists());
    }

    #[tokio::test]
    async fn recovers_reverse_state_with_a_valid_staged_copy() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        assert!(old_live_database(data, "old").await);
        std::fs::write(data.join(format!("{DB_FILE}-journal")), b"").unwrap();
        let stamp = "2026-11-30T12-30-00-000Z";
        let id = restored_backup(data, "restored").await;
        for suffix in ["-wal", "-shm", "-journal"] {
            std::fs::rename(
                data.join(format!("{DB_FILE}{suffix}")),
                safety_path(&backups, stamp, suffix),
            )
            .unwrap();
        }
        std::fs::copy(backups.join(&id), staged_path(data)).unwrap();
        std::fs::write(applying_path(&backups), b"{}").unwrap();

        apply_pending_restore(data).await.unwrap();

        assert_eq!(assert_recovered(data).await, "restored");
        assert!(safety_path(&backups, stamp, "-wal").is_file());
        assert!(safety_path(&backups, stamp, "-shm").is_file());
        assert!(safety_path(&backups, stamp, "-journal").is_file());
    }

    #[tokio::test]
    async fn recovers_applying_marker_after_removing_staged_sidecars() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        assert!(old_live_database(data, "old").await);
        let id = restored_backup(data, "restored").await;
        let staged = staged_path(data);
        std::fs::copy(backups.join(&id), &staged).unwrap();
        for suffix in ["-wal", "-shm", "-journal"] {
            std::fs::write(format!("{}{suffix}", staged.display()), b"stray sidecar").unwrap();
        }
        std::fs::write(applying_path(&backups), b"{}").unwrap();

        apply_pending_restore(data).await.unwrap();

        assert_eq!(assert_recovered(data).await, "restored");
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(
                !data.join(format!("{STAGED_FILE}{suffix}")).exists(),
                "staged {suffix} stayed beside the database"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_roll_back_keeps_the_marker_and_refuses_to_start() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        assert!(old_live_database(data, "old").await);
        std::fs::write(data.join(format!("{DB_FILE}-journal")), b"").unwrap();
        let id = restored_backup(data, "restored").await;
        std::fs::write(
            marker_path(&backups),
            serde_json::json!({ "id": id }).to_string(),
        )
        .unwrap();
        let live = data.join(DB_FILE);
        let mut progress = Progress {
            fail_rename_to: Some(live),
            ..Default::default()
        };

        let result = apply_pending_restore_with(data, &mut progress).await;

        assert!(result.is_err(), "startup must abort when rollback fails");
        assert!(
            applying_path(&backups).is_file(),
            "applying marker must stay"
        );
        assert!(staged_path(data).is_file(), "staged copy must stay");
        let applying: Applying =
            serde_json::from_slice(&std::fs::read(applying_path(&backups)).unwrap()).unwrap();
        let stamp = applying.stamp.expect("the marker has the safety stamp");
        assert!(safety_path(&backups, &stamp, "").is_file());
        apply_pending_restore(data).await.unwrap();
        assert_eq!(assert_recovered(data).await, "restored");
        assert!(safety_path(&backups, &stamp, "-journal").is_file());
    }

    #[tokio::test]
    async fn a_failed_recovery_rollback_keeps_the_marker_and_refuses_to_start() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let backups = data.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        assert!(old_live_database(data, "old").await);
        std::fs::write(data.join(format!("{DB_FILE}-journal")), b"").unwrap();
        let stamp = "2026-11-30T12-30-00-000Z";
        for suffix in SIDECARS {
            std::fs::rename(
                data.join(format!("{DB_FILE}{suffix}")),
                safety_path(&backups, stamp, suffix),
            )
            .unwrap();
        }
        std::fs::write(
            applying_path(&backups),
            serde_json::json!({ "stamp": stamp }).to_string(),
        )
        .unwrap();
        let mut progress = Progress {
            fail_rename_to: Some(data.join(format!("{DB_FILE}-wal"))),
            ..Default::default()
        };

        let result = apply_pending_restore_with(data, &mut progress).await;

        assert!(result.is_err(), "startup must abort when rollback fails");
        assert!(applying_path(&backups).is_file());
        assert!(!data.join(DB_FILE).exists());
        apply_pending_restore(data).await.unwrap();
        assert_eq!(assert_recovered(data).await, "old");
    }

    #[tokio::test]
    async fn a_stop_after_every_recovery_step_leaves_a_complete_database() {
        let stamp = "2026-11-30T12-30-00-000Z";
        let mut stopped_twice = false;
        for stop in 1..=32 {
            let root = tempfile::tempdir().unwrap();
            let data = root.path();
            legacy_interrupted_restore(data, stamp, true).await;
            let mut first = Progress {
                stop_after: Some(stop),
                ..Default::default()
            };
            let result = std::panic::AssertUnwindSafe(apply_pending_restore_with(data, &mut first))
                .catch_unwind()
                .await;
            match result {
                Ok(Ok(())) => {
                    assert_eq!(assert_recovered(data).await, "restored");
                    assert!(stopped_twice, "no second stop during recovery");
                    return;
                }
                Ok(Err(error)) => panic!("recovery failed at stop {stop}: {error}"),
                Err(_) => {
                    let mut second = Progress {
                        stop_after: Some(stop),
                        ..Default::default()
                    };
                    let again =
                        std::panic::AssertUnwindSafe(apply_pending_restore_with(data, &mut second))
                            .catch_unwind()
                            .await;
                    match again {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => panic!("second recovery failed at stop {stop}: {error}"),
                        Err(_) => stopped_twice = true,
                    }
                    apply_pending_restore(data).await.unwrap();
                    assert_eq!(assert_recovered(data).await, "restored");
                }
            }
        }
        panic!("recovery stop loop did not finish");
    }

    #[tokio::test]
    async fn a_stop_after_every_rollback_step_leaves_a_complete_database() {
        let stamp = "2026-11-30T12-30-00-000Z";
        let mut stopped_in_rollback = false;
        for stop in 1..=32 {
            let root = tempfile::tempdir().unwrap();
            let data = root.path();
            let backups = data.join("backups");
            std::fs::create_dir_all(&backups).unwrap();
            assert!(old_live_database(data, "old").await);
            std::fs::write(data.join(format!("{DB_FILE}-journal")), b"").unwrap();
            std::fs::write(
                applying_path(&backups),
                serde_json::json!({ "stamp": stamp }).to_string(),
            )
            .unwrap();
            let missing = data.join("missing.restoring");
            let mut progress = Progress {
                stop_after: Some(stop),
                ..Default::default()
            };
            let result = std::panic::AssertUnwindSafe(swap_in_with(
                data,
                &backups,
                &missing,
                stamp,
                &mut progress,
            ))
            .catch_unwind()
            .await;
            match result {
                Ok(Err(failure)) => {
                    assert!(failure.live_intact);
                    apply_pending_restore(data).await.unwrap();
                    assert_eq!(assert_recovered(data).await, "old");
                    assert!(stopped_in_rollback, "no stop during rollback");
                    return;
                }
                Ok(Ok(())) => panic!("swap must fail with a missing staged file"),
                Err(_) => {
                    if progress.step > 4 {
                        stopped_in_rollback = true;
                    }
                    apply_pending_restore(data).await.unwrap();
                    assert_eq!(assert_recovered(data).await, "old");
                }
            }
        }
        panic!("rollback stop loop did not finish");
    }

    #[tokio::test]
    async fn a_stop_after_every_recovery_rollback_step_leaves_a_complete_database() {
        let stamp = "2026-11-30T12-30-00-000Z";
        let mut stopped = false;
        for stop in 1..=32 {
            let root = tempfile::tempdir().unwrap();
            let data = root.path();
            let backups = data.join("backups");
            std::fs::create_dir_all(&backups).unwrap();
            assert!(old_live_database(data, "old").await);
            std::fs::write(data.join(format!("{DB_FILE}-journal")), b"").unwrap();
            for suffix in SIDECARS {
                std::fs::rename(
                    data.join(format!("{DB_FILE}{suffix}")),
                    safety_path(&backups, stamp, suffix),
                )
                .unwrap();
            }
            std::fs::write(applying_path(&backups), b"{}").unwrap();
            let mut progress = Progress {
                stop_after: Some(stop),
                ..Default::default()
            };
            let result =
                std::panic::AssertUnwindSafe(apply_pending_restore_with(data, &mut progress))
                    .catch_unwind()
                    .await;
            match result {
                Ok(Ok(())) => {
                    assert_eq!(assert_recovered(data).await, "old");
                    assert!(stopped, "no stop during recovery rollback");
                    return;
                }
                Ok(Err(error)) => panic!("recovery failed at stop {stop}: {error}"),
                Err(_) => {
                    stopped = true;
                    apply_pending_restore(data).await.unwrap();
                    assert_eq!(assert_recovered(data).await, "old");
                }
            }
        }
        panic!("recovery rollback stop loop did not finish");
    }

    #[tokio::test]
    async fn stale_partials_are_removed_and_other_files_stay() {
        let dir = tempfile::tempdir().unwrap();
        let partial = dir
            .path()
            .join("unseenarr-2026-11-30T15-00-00-000Z.db.partial");
        let other = dir.path().join("notes.partial");
        std::fs::write(&partial, b"x").unwrap();
        std::fs::write(&other, b"x").unwrap();
        remove_stale_partials(dir.path()).await;
        assert!(!partial.exists());
        assert!(other.exists());
    }
}
