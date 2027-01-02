//! Cross-seeding completed downloads (issue #746, docs/06-state-machines.md).
//!
//! A completed torrent added by Unseenarr is matched against releases of the
//! other enabled indexers that turned cross-seeding on. The target release
//! file is fetched, its files are compared with the source files, and only an
//! exact or renamed match is added stopped to qBittorrent on top of them. The
//! client then rechecks it and starts it only when it is complete. Nothing
//! here writes a download row, creates an import or changes the library.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::Utc;
use db::entities::{download_clients, downloads};
use unseenarr_core::indexer::{DownloadedRelease, IndexerRelease, MovieQuery, TvQuery};
use unseenarr_core::naming::normalize_title;
use unseenarr_core::qbittorrent::{
    ContentLayout, ExistingTorrent, QbClient, QbError, RecheckResult, Torrent,
};
use unseenarr_core::scoring::Protocol;
use unseenarr_core::search::{CachedRelease, CachedTarget};
use unseenarr_core::seed_obligation::SeedObligation;
use unseenarr_core::torrent as torrent_file;
use unseenarr_core::torrent_match::{self, MatchKind};
use unseenarr_core::tv_release;

use crate::AppState;
use crate::download_clients::{ConnectedClient, connect};
use crate::grab::{apply_seed_goals, client_lock_key, grab_seed_obligation};
use crate::indexer_backoff::{IndexerFailure, record_failure, record_success, skipped_message};
use crate::indexer_factory::IndexerFactory;

/// Scheduled task that slowly scans existing torrents for cross-seeds.
pub const TASK_NAME: &str = "cross_seed.scan";
/// How many source torrents one scheduled scan visits.
const SCAN_BATCH: usize = 5;
/// The default tag put on a torrent added as a cross-seed. The configured
/// tag is `cross_seed.tag`.
pub const CROSS_SEED_TAG: &str = "cross-seed";
/// The lock key shared by every cross-seed run and resume.
const RUN_LOCK: &str = "cross_seed";
/// Most waiting feeds kept per indexer. Older feeds of the same indexer are
/// dropped when more arrive.
const MAX_PENDING_RSS_FEEDS_PER_INDEXER: usize = 4;

/// Jobs queued by the download poll and RSS sync. The poll and RSS return
/// without waiting; the worker processes them one at a time and stops with
/// shutdown.
#[derive(Clone, Default)]
pub(crate) struct Trigger {
    inner: Arc<TriggerInner>,
}

#[derive(Default)]
struct TriggerInner {
    notify: tokio::sync::Notify,
    pending: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    poll: bool,
    scan_all: bool,
    rss: Vec<(i32, String, Vec<IndexerRelease>)>,
}

impl Trigger {
    fn poll(&self) {
        self.lock().poll = true;
        self.inner.notify.notify_one();
    }

    fn scan_all(&self) {
        self.lock().scan_all = true;
        self.inner.notify.notify_one();
    }

    fn rss(&self, feeds: Vec<(i32, String, Vec<IndexerRelease>)>) {
        if feeds.is_empty() {
            return;
        }
        let mut pending = self.lock();
        pending.rss.extend(feeds);
        let mut kept_per_indexer: HashMap<i32, usize> = HashMap::new();
        let mut kept = Vec::new();
        for feed in pending.rss.drain(..).rev() {
            let count = kept_per_indexer.entry(feed.0).or_default();
            if *count < MAX_PENDING_RSS_FEEDS_PER_INDEXER {
                *count += 1;
                kept.push(feed);
            }
        }
        kept.reverse();
        pending.rss = kept;
        drop(pending);
        self.inner.notify.notify_one();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn take(&self) -> Option<Pending> {
        let mut pending = self.lock();
        if !pending.poll && !pending.scan_all && pending.rss.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut *pending))
    }
}

/// Queues the completion search after a download poll. Returns at once.
pub fn trigger_poll(state: &AppState) {
    state.cross_seed_trigger.poll();
}

/// Queues a full cross-seed scan in the background. Returns at once.
pub fn trigger_scan_all(state: &AppState) {
    state.cross_seed_trigger.scan_all();
}

/// Queues RSS results for cross-seed matching. Returns at once. Does nothing
/// when no indexer has cross-seeding on.
pub async fn trigger_rss(state: &AppState, feeds: Vec<(i32, String, Vec<IndexerRelease>)>) {
    if feeds.is_empty() {
        return;
    }
    if !crate::cross_seed_settings::enabled(state)
        .await
        .unwrap_or(false)
    {
        return;
    }
    let targets: HashSet<i32> = match db::indexers::list(&state.db).await {
        Ok(rows) => rows
            .into_iter()
            .filter(|indexer| {
                indexer.model.enabled
                    && indexer.model.enable_cross_seed
                    && matches!(
                        indexer.model.kind.as_str(),
                        unseenarr_core::indexer::TORZNAB | unseenarr_core::indexer::CARDIGANN
                    )
            })
            .map(|indexer| indexer.model.id)
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "cross-seed could not check its targets for RSS");
            return;
        }
    };
    if targets.is_empty() {
        return;
    }
    let feeds: Vec<_> = feeds
        .into_iter()
        .filter(|(indexer_id, _, _)| targets.contains(indexer_id))
        .collect();
    if !feeds.is_empty() {
        state.cross_seed_trigger.rss(feeds);
    }
}

/// The background worker for queued completion and RSS jobs. It stops when
/// the shutdown token is cancelled, including while a job is in flight.
pub async fn worker(state: AppState) {
    loop {
        if let Some(pending) = state.cross_seed_trigger.take() {
            let work = process_pending(&state, pending);
            tokio::select! {
                biased;
                _ = state.shutdown.cancelled() => break,
                _ = work => {}
            }
            continue;
        }
        let notified = state.cross_seed_trigger.inner.notify.notified();
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = notified => {}
        }
    }
}

async fn process_pending(state: &AppState, pending: Pending) {
    if pending.poll
        && let Err(error) = after_poll(state).await
    {
        tracing::warn!(%error, "cross-seed completion job failed");
    }
    if pending.scan_all
        && let Err(error) = scan_all(state).await
    {
        tracing::warn!(%error, "cross-seed full scan failed");
    }
    for feed in pending.rss {
        if let Err(error) = on_rss(state, &[feed]).await {
            tracing::warn!(%error, "cross-seed RSS job failed");
        }
    }
}

#[derive(Clone)]
struct SourceSnapshot {
    download: downloads::Model,
    client: download_clients::Model,
    torrent: Torrent,
    local_content: String,
    size: Option<u64>,
    client_hashes: Arc<HashSet<String>>,
}

enum CandidateOutcome {
    /// The release was checked, rejected or added.
    Checked,
    /// The release was added and is now seeding.
    Added,
    /// The target indexer's grab limit is reached; skip its other releases.
    LimitReached,
}

/// Runs the slow scheduled scan. It resumes any add interrupted by a restart,
/// then visits the least recently scanned source torrents, up to
/// [`SCAN_BATCH`] per run, so the scan stays gentle and inside indexer limits.
pub async fn run(state: &AppState) -> Result<(), String> {
    let _guard = state.grabs.acquire(RUN_LOCK).await;
    if !crate::cross_seed_settings::enabled(state).await? {
        return Ok(());
    }
    if crate::automation::paused(state).await {
        return Ok(());
    }
    resume_adding(state).await?;
    let targets = target_indexers(state).await?;
    if targets.is_empty() {
        return Ok(());
    }
    let tracking = db::cross_seeds::source_tracking(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let mut sources = load_sources(state).await;
    sources.sort_by_key(|source| {
        let scanned = tracking
            .get(&source.download.id)
            .and_then(|row| row.scanned_at.clone());
        (
            scanned.is_some(),
            scanned.unwrap_or_default(),
            source.download.id,
        )
    });
    let now = db::now();
    for source in sources.into_iter().take(SCAN_BATCH) {
        if !search_source(state, &source, &targets).await {
            continue;
        }
        if let Err(error) = db::cross_seeds::mark_scanned(&state.db, source.download.id, &now).await
        {
            tracing::warn!(
                download_id = source.download.id,
                %error,
                "could not record the cross-seed scan"
            );
        }
    }
    Ok(())
}

/// Scans one source download now. Returns false when the feature is off,
/// automation is paused, no target indexer is available, or the download has
/// no completed torrent in its client.
pub async fn scan_download(state: &AppState, download_id: i32) -> Result<bool, String> {
    let _guard = state.grabs.acquire(RUN_LOCK).await;
    if !crate::cross_seed_settings::enabled(state).await? {
        return Ok(false);
    }
    if crate::automation::paused(state).await {
        return Ok(false);
    }
    let targets = target_indexers(state).await?;
    if targets.is_empty() {
        return Ok(false);
    }
    let sources = load_sources_for(state, Some(download_id)).await;
    let now = db::now();
    let mut scanned = false;
    for source in sources {
        if !search_source(state, &source, &targets).await {
            continue;
        }
        if let Err(error) = db::cross_seeds::mark_scanned(&state.db, source.download.id, &now).await
        {
            tracing::warn!(
                download_id = source.download.id,
                %error,
                "could not record the cross-seed scan"
            );
        }
        scanned = true;
    }
    Ok(scanned)
}

/// Scans every source download now without the scheduled batch limit.
pub async fn scan_all(state: &AppState) -> Result<usize, String> {
    let _guard = state.grabs.acquire(RUN_LOCK).await;
    if !crate::cross_seed_settings::enabled(state).await? {
        return Ok(0);
    }
    if crate::automation::paused(state).await {
        return Ok(0);
    }
    let targets = target_indexers(state).await?;
    if targets.is_empty() {
        return Ok(0);
    }
    resume_adding(state).await?;
    let sources = load_sources(state).await;
    let now = db::now();
    let mut scanned = 0;
    for source in sources {
        if !search_source(state, &source, &targets).await {
            continue;
        }
        if let Err(error) = db::cross_seeds::mark_scanned(&state.db, source.download.id, &now).await
        {
            tracing::warn!(
                download_id = source.download.id,
                %error,
                "could not record the cross-seed scan"
            );
        }
        scanned += 1;
    }
    Ok(scanned)
}

/// Resumes cross-seed adds interrupted between the stopped add and the
/// recheck. Rows already in `adding` are settled with a fresh recheck; an
/// incomplete torrent stays stopped. Public so a caller can run the recovery
/// directly.
pub async fn resume_pending(state: &AppState) -> Result<(), String> {
    let _guard = state.grabs.acquire(RUN_LOCK).await;
    if !crate::cross_seed_settings::enabled(state).await? {
        return Ok(());
    }
    resume_adding(state).await
}

async fn resume_adding(state: &AppState) -> Result<(), String> {
    let rows = db::cross_seeds::list_adding(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    for row in rows {
        resume_row(state, &row).await;
    }
    Ok(())
}

async fn resume_row(state: &AppState, row: &db::entities::cross_seeds::Model) {
    let Some(client_id) = row.download_client_id else {
        mark_row(
            state,
            row.id,
            "failed",
            Some("the download client is missing"),
        )
        .await;
        return;
    };
    let stored = match db::download_clients::find(&state.db, client_id).await {
        Ok(Some(stored)) => stored,
        Ok(None) => {
            mark_row(
                state,
                row.id,
                "failed",
                Some("the download client no longer exists"),
            )
            .await;
            return;
        }
        Err(error) => {
            tracing::warn!(cross_seed_id = row.id, %error, "cross-seed resume could not read the client");
            return;
        }
    };
    let client = stored.model;
    if client.kind != "qbittorrent" || !client.enabled {
        return;
    }
    let target_indexer = match row.target_indexer_id {
        Some(id) => match db::indexers::find(&state.db, id).await {
            Ok(Some(indexer)) => Some(indexer),
            Ok(None) => {
                mark_row(
                    state,
                    row.id,
                    "failed",
                    Some("the target indexer no longer exists"),
                )
                .await;
                return;
            }
            Err(error) => {
                tracing::warn!(cross_seed_id = row.id, %error, "cross-seed resume could not read the indexer");
                return;
            }
        },
        None => None,
    };
    let Some(hash) = row.target_info_hash.as_deref() else {
        mark_row(
            state,
            row.id,
            "failed",
            Some("the torrent hash was not recorded"),
        )
        .await;
        return;
    };
    let qb = match connect(state, &client) {
        Ok(ConnectedClient::Qbittorrent(qb)) => qb,
        Ok(ConnectedClient::Sabnzbd(_)) => return,
        Err(problem) => {
            tracing::warn!(cross_seed_id = row.id, detail = %problem.title, "cross-seed resume cannot reach the client");
            return;
        }
    };
    let local_target = local_target_for_row(&client, row);
    match qb.settle_existing(&client.category, hash, true).await {
        Ok(Some(RecheckResult::Complete { .. })) => {
            apply_row_seed_goals(state, &qb, row, target_indexer.as_ref()).await;
            mark_row(state, row.id, "seeding", None).await;
        }
        Ok(Some(RecheckResult::Incomplete { progress })) => {
            apply_row_seed_goals(state, &qb, row, target_indexer.as_ref()).await;
            let reason = format!("the recheck left the torrent at {:.0}%", progress * 100.0);
            mark_row(state, row.id, "incomplete", Some(&reason)).await;
        }
        Ok(None) => match cleanup_if_client_lacks(&qb, hash, local_target.as_deref()).await {
            TorrentPresence::Absent => {
                if let Err(error) = db::cross_seeds::delete(&state.db, row.id).await {
                    tracing::warn!(
                        cross_seed_id = row.id,
                        %error,
                        "could not delete the cross-seed row whose torrent is missing"
                    );
                }
            }
            TorrentPresence::Elsewhere => {
                mark_row(
                    state,
                    row.id,
                    "failed",
                    Some("the torrent is in another category"),
                )
                .await;
            }
            TorrentPresence::Unknown => {
                mark_row(
                    state,
                    row.id,
                    "adding",
                    Some("could not verify the torrent in the client"),
                )
                .await;
            }
        },
        Err(error) if is_final_release_error(&error) => {
            cleanup_if_client_lacks(&qb, hash, local_target.as_deref()).await;
            mark_row(state, row.id, "failed", Some(&error.to_string())).await;
        }
        Err(error) => {
            tracing::warn!(cross_seed_id = row.id, %error, "cross-seed resume will retry a temporary client error");
            mark_row(state, row.id, "adding", Some(&error.to_string())).await;
        }
    }
}

fn is_final_release_error(error: &QbError) -> bool {
    matches!(error, QbError::Release(_))
}

fn is_final_upload_error(error: &QbError) -> bool {
    matches!(error, QbError::Release(_) | QbError::Rejected)
}

#[cfg(unix)]
fn has_multiple_links(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() > 1
}

#[cfg(windows)]
fn has_multiple_links(_meta: &std::fs::Metadata) -> bool {
    // The target folder belongs to this code and only ever holds its links.
    true
}

fn local_target_for_row(
    client: &download_clients::Model,
    row: &db::entities::cross_seeds::Model,
) -> Option<PathBuf> {
    if row.match_kind.as_deref() != Some("renamed") {
        return None;
    }
    let remote = row.target_save_path.as_deref()?;
    Some(PathBuf::from(crate::import_sources::local_path(
        client.remote_path.as_deref(),
        client.local_path.as_deref(),
        remote,
    )))
}

fn is_cross_seed_hash(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        name.len() == 40
            && name
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn remove_hardlinked_folder(root: &Path) -> io::Result<()> {
    let valid_name = root.file_name().is_some_and(is_cross_seed_hash);
    let valid_parent = root
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == ".cross-seed");
    if !valid_name || !valid_parent {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a .cross-seed/<info hash> folder",
        ));
    }
    match std::fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    remove_hardlinks_inside(root)?;
    match std::fs::remove_dir(root) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
            ) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    }
    if let Some(parent) = root.parent()
        && parent.file_name().is_some_and(|name| name == ".cross-seed")
    {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

fn remove_hardlinks_inside(dir: &Path) -> io::Result<()> {
    let entries = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    for entry in entries {
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            remove_hardlinks_inside(&path)?;
            match std::fs::remove_dir(&path) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
                    ) => {}
                Err(error) => return Err(error),
            }
        } else if meta.is_file() && has_multiple_links(&meta) {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

async fn cleanup_hardlinked_folder(path: Option<PathBuf>) {
    let Some(path) = path else { return };
    let shown = path.display().to_string();
    match tokio::task::spawn_blocking(move || remove_hardlinked_folder(&path)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(
            %error,
            path = %shown,
            "cross-seed could not remove the renamed link folder"
        ),
        Err(error) => tracing::warn!(
            %error,
            path = %shown,
            "cross-seed link cleanup task failed"
        ),
    }
}

enum TorrentPresence {
    Absent,
    Elsewhere,
    Unknown,
}

async fn cleanup_if_client_lacks(
    qb: &QbClient,
    hash: &str,
    target: Option<&Path>,
) -> TorrentPresence {
    match qb.all_torrents().await {
        Ok(torrents) => {
            if torrents
                .iter()
                .any(|torrent| torrent.hash.eq_ignore_ascii_case(hash))
            {
                return TorrentPresence::Elsewhere;
            }
            if let Some(target) = target {
                cleanup_hardlinked_folder(Some(target.to_path_buf())).await;
            }
            TorrentPresence::Absent
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "cross-seed leaves the renamed links because the client state is unknown"
            );
            TorrentPresence::Unknown
        }
    }
}

fn remote_is_inside(target: &str, root: &str) -> bool {
    let windows =
        root.contains('\\') || root.as_bytes().get(1) == Some(&b':') || root.starts_with("//");
    let normalize = |value: &str| {
        let mut text = if windows {
            value.replace('\\', "/")
        } else {
            value.to_owned()
        };
        if windows {
            text.make_ascii_lowercase();
        }
        text
    };
    let target = normalize(target);
    let root = normalize(root);
    if root.chars().all(|ch| ch == '/') {
        return !root.is_empty() && target.starts_with('/') && target.len() > root.len();
    }
    let root = root.trim_end_matches('/');
    target.len() > root.len()
        && target.starts_with(root)
        && target.as_bytes().get(root.len()) == Some(&b'/')
}

async fn apply_row_seed_goals(
    state: &AppState,
    qb: &QbClient,
    row: &db::entities::cross_seeds::Model,
    indexer: Option<&db::indexers::Indexer>,
) {
    let Some(indexer) = indexer else { return };
    let Some(hash) = row.target_info_hash.as_deref() else {
        return;
    };
    let is_tv = match row.source_download_id {
        Some(download_id) => db::downloads::find(&state.db, download_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|download| download.show_id.is_some()),
        None => false,
    };
    let cached = cached_release(
        0,
        is_tv,
        indexer,
        &row.target_release_title,
        None,
        None,
        None,
    );
    apply_seed_goals(qb, hash, &indexer.model, &cached).await;
}

async fn mark_row(state: &AppState, id: i32, state_str: &str, reason: Option<&str>) {
    if let Err(error) = db::cross_seeds::set_state(&state.db, id, state_str, reason).await {
        tracing::warn!(cross_seed_id = id, %error, "could not update the cross-seed row");
    }
}

/// Runs the completion trigger after a download poll. A source whose
/// completion search has not run yet is searched on the other enabled
/// cross-seed indexers.
pub async fn after_poll(state: &AppState) -> Result<(), String> {
    let _guard = state.grabs.acquire(RUN_LOCK).await;
    if !crate::cross_seed_settings::enabled(state).await? {
        return Ok(());
    }
    if crate::automation::paused(state).await {
        return Ok(());
    }
    resume_adding(state).await?;
    let targets = target_indexers(state).await?;
    if targets.is_empty() {
        return Ok(());
    }
    let tracking = db::cross_seeds::source_tracking(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let sources = load_sources(state).await;
    let now = db::now();
    for source in sources {
        if tracking
            .get(&source.download.id)
            .is_some_and(|row| row.searched_at.is_some())
        {
            continue;
        }
        // Only a download that completed after cross-seeding was turned on
        // belongs to the completion trigger. Older torrents are left to the
        // slow scan and RSS matching.
        let Some(completed_at) = source.download.completed_at.as_deref() else {
            continue;
        };
        let eligible: Vec<db::indexers::Indexer> = targets
            .iter()
            .filter(|indexer| {
                source.download.indexer_id != Some(indexer.model.id)
                    && indexer
                        .model
                        .cross_seed_enabled_at
                        .as_deref()
                        .is_some_and(|enabled| enabled <= completed_at)
            })
            .cloned()
            .collect();
        if eligible.is_empty() {
            continue;
        }
        if !search_source(state, &source, &eligible).await {
            continue;
        }
        if let Err(error) =
            db::cross_seeds::mark_searched(&state.db, source.download.id, &now).await
        {
            tracing::warn!(
                download_id = source.download.id,
                %error,
                "could not record the cross-seed completion search"
            );
        }
    }
    Ok(())
}

/// Uses RSS results to find matches for completed downloads. Each feed is the
/// new items of one indexer; only indexers with cross-seeding on are targets.
pub async fn on_rss(
    state: &AppState,
    feeds: &[(i32, String, Vec<IndexerRelease>)],
) -> Result<(), String> {
    let _guard = state.grabs.acquire(RUN_LOCK).await;
    if !crate::cross_seed_settings::enabled(state).await? {
        return Ok(());
    }
    if crate::automation::paused(state).await {
        return Ok(());
    }
    let targets = target_indexers(state).await?;
    if targets.is_empty() {
        return Ok(());
    }
    let sources = load_sources(state).await;
    if sources.is_empty() {
        return Ok(());
    }
    let by_id: HashMap<i32, &db::indexers::Indexer> = targets
        .iter()
        .map(|indexer| (indexer.model.id, indexer))
        .collect();
    for (indexer_id, _, payloads) in feeds {
        let Some(indexer) = by_id.get(indexer_id) else {
            continue;
        };
        if let Some(message) = skipped_message(&indexer.model, Utc::now()) {
            tracing::debug!(indexer = %indexer.model.name, %message, "cross-seed RSS skips a backed-off indexer");
            continue;
        }
        let mut limit_reached = false;
        for payload in payloads {
            for source in &sources {
                if limit_reached {
                    break;
                }
                if source.download.indexer_id == Some(*indexer_id) {
                    continue;
                }
                if !candidate_matches_source(source, payload) {
                    continue;
                }
                match process_candidate(state, source, indexer, payload).await {
                    CandidateOutcome::Added => break,
                    CandidateOutcome::LimitReached => limit_reached = true,
                    CandidateOutcome::Checked => {}
                }
            }
            if limit_reached {
                break;
            }
        }
    }
    Ok(())
}

async fn target_indexers(state: &AppState) -> Result<Vec<db::indexers::Indexer>, String> {
    if !crate::cross_seed_settings::enabled(state).await? {
        return Ok(Vec::new());
    }
    Ok(db::indexers::list(&state.db)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|indexer| {
            indexer.model.enabled
                && indexer.model.enable_cross_seed
                && matches!(
                    indexer.model.kind.as_str(),
                    unseenarr_core::indexer::TORZNAB | unseenarr_core::indexer::CARDIGANN
                )
        })
        .collect())
}

async fn load_sources(state: &AppState) -> Vec<SourceSnapshot> {
    load_sources_for(state, None).await
}

async fn load_sources_for(state: &AppState, only_download: Option<i32>) -> Vec<SourceSnapshot> {
    let rows = match db::cross_seeds::list_source_downloads(&state.db).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cross-seed could not list source downloads");
            return Vec::new();
        }
    };
    let rows: Vec<downloads::Model> = match only_download {
        Some(id) => rows.into_iter().filter(|row| row.id == id).collect(),
        None => rows,
    };
    if rows.is_empty() {
        return Vec::new();
    }
    let clients = match db::download_clients::list(&state.db).await {
        Ok(clients) => clients,
        Err(error) => {
            tracing::warn!(%error, "cross-seed could not list download clients");
            return Vec::new();
        }
    };
    let mut by_client: HashMap<i32, Vec<downloads::Model>> = HashMap::new();
    for row in rows {
        if let Some(client_id) = row.download_client_id {
            by_client.entry(client_id).or_default().push(row);
        }
    }
    let mut sources = Vec::new();
    for client in clients {
        let Some(downloads) = by_client.remove(&client.model.id) else {
            continue;
        };
        let model = &client.model;
        if !model.enabled || model.kind != "qbittorrent" {
            continue;
        }
        let qb = match connect(state, model) {
            Ok(ConnectedClient::Qbittorrent(qb)) => qb,
            _ => continue,
        };
        let torrents = match qb.torrents(&model.category).await {
            Ok(torrents) => torrents,
            Err(error) => {
                tracing::warn!(client_id = model.id, %error, "cross-seed cannot list the client");
                continue;
            }
        };
        let client_hashes: Arc<HashSet<String>> = match qb.all_torrents().await {
            Ok(all) => Arc::new(
                all.into_iter()
                    .map(|torrent| torrent.hash.to_ascii_lowercase())
                    .collect(),
            ),
            Err(error) => {
                tracing::warn!(
                    client_id = model.id,
                    %error,
                    "cross-seed cannot list all torrents of the client"
                );
                continue;
            }
        };
        let mut by_hash: HashMap<String, Torrent> = torrents
            .into_iter()
            .map(|torrent| (torrent.hash.to_ascii_lowercase(), torrent))
            .collect();
        for download in downloads {
            let key = db::downloads::client_item_key("qbittorrent", &download.client_download_id);
            let Some(torrent) = by_hash.remove(&key) else {
                continue;
            };
            if !torrent.is_complete_for_seeding() {
                continue;
            }
            let remote_content = {
                let direct = torrent.content_path.trim();
                if direct.is_empty() {
                    download.content_path.as_deref().unwrap_or("").trim()
                } else {
                    direct
                }
            };
            if remote_content.is_empty() {
                continue;
            }
            let local_content = crate::import_sources::local_path(
                model.remote_path.as_deref(),
                model.local_path.as_deref(),
                remote_content,
            );
            if !tokio::fs::try_exists(&local_content).await.unwrap_or(false) {
                continue;
            }
            let size = (torrent.size > 0)
                .then_some(torrent.size as u64)
                .or_else(|| (download.size > 0).then_some(download.size as u64));
            sources.push(SourceSnapshot {
                download,
                client: model.clone(),
                torrent,
                local_content,
                size,
                client_hashes: Arc::clone(&client_hashes),
            });
        }
    }
    sources
}

async fn search_source(
    state: &AppState,
    source: &SourceSnapshot,
    targets: &[db::indexers::Indexer],
) -> bool {
    let configured_categories = crate::cross_seed_settings::categories(state)
        .await
        .unwrap_or_default();
    let mut ran_query = false;
    for indexer in targets {
        let model = &indexer.model;
        if source.download.indexer_id == Some(model.id) {
            continue;
        }
        if let Some(message) = skipped_message(model, Utc::now()) {
            tracing::debug!(indexer = %model.name, %message, "cross-seed skips a backed-off indexer");
            continue;
        }
        if IndexerFactory::check_kind(&model.kind).is_err() {
            continue;
        }
        let api_key = match crate::indexer_factory::api_key(state, model) {
            Ok(key) => key,
            Err(_) => continue,
        };
        let factory = IndexerFactory::new(state, &[model]).await;
        let client = match factory.build(state, model, api_key.expose()) {
            Ok(client) => client,
            Err(error) => {
                tracing::debug!(indexer = %model.name, message = %error.message(), "cross-seed skips an indexer");
                continue;
            }
        };
        let keep_for_manual = crate::indexer_ranking::enabled(state).await;
        if let Some(limit) =
            crate::indexer_limits::reserve_automatic_query(state, model, keep_for_manual)
        {
            tracing::debug!(indexer = %model.name, message = %limit.message, "cross-seed query skipped");
            continue;
        }
        ran_query = true;
        let client = crate::indexer_history::recorded_client(
            state.indexer_history.clone(),
            client,
            model.id,
            model.name.clone(),
            db::indexer_history::Source::Automatic,
        );
        let caps = match state
            .indexer_caps
            .caps(
                model.id,
                &model.url,
                &model.kind,
                &model.api_key,
                client.as_ref(),
            )
            .await
        {
            Ok(caps) => caps,
            Err(error) => {
                let failure = IndexerFailure::from_indexer(&error);
                record_failure(state, model.id, &failure).await;
                tracing::warn!(indexer = %model.name, message = %failure.message, "cross-seed caps failed");
                continue;
            }
        };
        let result = match search_query(
            state,
            source,
            model,
            &caps,
            client.as_ref(),
            &configured_categories,
        )
        .await
        {
            Ok(result) => result,
            Err(failure) => {
                record_failure(state, model.id, &failure).await;
                tracing::warn!(indexer = %model.name, message = %failure.message, "cross-seed search failed");
                continue;
            }
        };
        record_success(state, model.id).await;
        for release in result {
            if !candidate_matches_source(source, &release) {
                continue;
            }
            match process_candidate(state, source, indexer, &release).await {
                CandidateOutcome::LimitReached => break,
                CandidateOutcome::Added | CandidateOutcome::Checked => {}
            }
        }
    }
    ran_query
}

async fn search_query(
    state: &AppState,
    source: &SourceSnapshot,
    model: &db::entities::indexers::Model,
    caps: &unseenarr_core::indexer::Caps,
    client: &dyn unseenarr_core::indexer::Indexer,
    configured_categories: &[i32],
) -> Result<Vec<IndexerRelease>, IndexerFailure> {
    if let Some(movie_id) = source.download.movie_id {
        let movie = db::movies::find(&state.db, movie_id)
            .await
            .map_err(|error| IndexerFailure::not_retryable(error.to_string()))?
            .ok_or_else(|| IndexerFailure::not_retryable("the movie no longer exists"))?;
        let categories: Vec<i32> = if configured_categories.is_empty() {
            serde_json::from_value(model.categories.clone()).map_err(|_| {
                IndexerFailure::not_retryable("the stored categories could not be read")
            })?
        } else {
            configured_categories.to_vec()
        };
        let query = MovieQuery {
            tmdb_id: Some(movie.model.tmdb_id),
            imdb_id: movie.model.imdb_id.clone(),
            title: movie.model.title.clone(),
            year: Some(movie.model.year),
            categories,
        };
        client
            .search_movie(caps, &query)
            .await
            .map_err(|error| IndexerFailure::from_indexer(&error))
    } else if let Some(show_id) = source.download.show_id {
        let show = db::shows::find(&state.db, show_id)
            .await
            .map_err(|error| IndexerFailure::not_retryable(error.to_string()))?
            .ok_or_else(|| IndexerFailure::not_retryable("the show no longer exists"))?;
        let episodes = db::shows::episodes_of_download(&state.db, source.download.id)
            .await
            .map_err(|error| IndexerFailure::not_retryable(error.to_string()))?;
        let first = episodes.first();
        let parsed = tv_release::parse(&source.download.release_title);
        let season_pack = matches!(
            parsed.release_type,
            tv_release::TvReleaseType::SeasonPack | tv_release::TvReleaseType::MultiSeasonPack
        );
        let categories: Vec<i32> = if configured_categories.is_empty() {
            let category_json = if model.tv_categories == serde_json::json!([]) {
                model.categories.clone()
            } else {
                model.tv_categories.clone()
            };
            serde_json::from_value(category_json).map_err(|_| {
                IndexerFailure::not_retryable("the stored categories could not be read")
            })?
        } else {
            configured_categories.to_vec()
        };
        let query = TvQuery {
            tvdb_id: show.tvdb_id,
            tmdb_id: show.tmdb_id,
            imdb_id: show.imdb_id.clone(),
            title: show.title.clone(),
            season: first.and_then(|episode| u16::try_from(episode.season_number).ok()),
            episode: if season_pack {
                None
            } else {
                first.and_then(|episode| u16::try_from(episode.episode_number).ok())
            },
            categories,
        };
        client
            .search_tv(caps, &query)
            .await
            .map_err(|error| IndexerFailure::from_indexer(&error))
    } else {
        Ok(Vec::new())
    }
}

fn candidate_matches_source(source: &SourceSnapshot, release: &IndexerRelease) -> bool {
    if release.protocol != Protocol::Torrent {
        return false;
    }
    if let (Some(want), Some(got)) = (source.size, release.size)
        && !sizes_within_tolerance(want, got)
    {
        return false;
    }
    if source.download.show_id.is_some() {
        let want = tv_release::parse(&source.download.release_title);
        let got = tv_release::parse(&release.title);
        if normalize_title(&want.title) != normalize_title(&got.title) {
            return false;
        }
        if let (Some(a), Some(b)) = (want.year, got.year)
            && a != b
        {
            return false;
        }
        if !want.seasons.is_empty() && !got.seasons.is_empty() && want.seasons != got.seasons {
            return false;
        }
        if !want.episodes.is_empty() && !got.episodes.is_empty() && want.episodes != got.episodes {
            return false;
        }
        true
    } else {
        let want = unseenarr_core::release::parse(&source.download.release_title);
        let got = unseenarr_core::release::parse(&release.title);
        normalize_title(&want.title) == normalize_title(&got.title)
            && want
                .year
                .zip(got.year)
                .is_none_or(|(left, right)| left == right)
    }
}

/// Trackers often round a release size. Allow two percent before fetching
/// the torrent file; the file match and the recheck still decide.
fn sizes_within_tolerance(first: u64, second: u64) -> bool {
    let difference = first.abs_diff(second);
    let largest = first.max(second);
    u128::from(difference) * 100 <= u128::from(largest) * 2
}

async fn already_checked(
    state: &AppState,
    source: &SourceSnapshot,
    indexer_id: i32,
    guid: &str,
) -> bool {
    match db::cross_seeds::is_checked(
        &state.db,
        Some(source.client.id),
        &source.download.client_download_id,
        Some(indexer_id),
        guid,
    )
    .await
    {
        Ok(checked) => checked,
        Err(error) => {
            tracing::warn!(%error, "cross-seed cannot read its checked releases");
            true
        }
    }
}

async fn process_candidate(
    state: &AppState,
    source: &SourceSnapshot,
    indexer: &db::indexers::Indexer,
    release: &IndexerRelease,
) -> CandidateOutcome {
    let model = &indexer.model;
    let guid = release_guid(release);
    if already_checked(state, source, model.id, &guid).await {
        return CandidateOutcome::Checked;
    }
    let source_hash = source.download.client_download_id.to_ascii_lowercase();
    if let Some(hash) = release.info_hash.as_deref()
        && hash.eq_ignore_ascii_case(&source_hash)
    {
        record_rejected(
            state,
            source,
            indexer,
            release,
            &guid,
            "the release is the same torrent as the source",
            Some(source_hash.as_str()),
            None,
            None,
            None,
        )
        .await;
        return CandidateOutcome::Checked;
    }
    if let Some(hash) = release.info_hash.as_deref() {
        let hash = hash.to_ascii_lowercase();
        if source.client_hashes.contains(&hash) {
            record_rejected(
                state,
                source,
                indexer,
                release,
                &guid,
                "the torrent is already in the client",
                Some(hash.as_str()),
                None,
                None,
                None,
            )
            .await;
            return CandidateOutcome::Checked;
        }
    }
    if release
        .download_url
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        record_rejected(
            state,
            source,
            indexer,
            release,
            &guid,
            "the release has no torrent file",
            None,
            None,
            None,
            None,
        )
        .await;
        return CandidateOutcome::Checked;
    }
    let api_key = match crate::indexer_factory::api_key(state, model) {
        Ok(key) => key,
        Err(_) => return CandidateOutcome::Checked,
    };
    let factory = IndexerFactory::new(state, &[model]).await;
    let client = match factory.build(state, model, api_key.expose()) {
        Ok(client) => client,
        Err(error) => {
            tracing::debug!(indexer = %model.name, message = %error.message(), "cross-seed cannot build the indexer client");
            return CandidateOutcome::Checked;
        }
    };
    let keep_for_manual = crate::indexer_ranking::enabled(state).await;
    if let Some(limit) = crate::indexer_limits::reserve_grab(state, model, keep_for_manual) {
        tracing::debug!(indexer = %model.name, message = %limit.message, "cross-seed grab skipped");
        return CandidateOutcome::LimitReached;
    }
    let started = Instant::now();
    let client = crate::indexer_history::recorded_client(
        state.indexer_history.clone(),
        client,
        model.id,
        model.name.clone(),
        db::indexer_history::Source::Automatic,
    );
    let downloaded = client.download_release(release).await;
    let bytes = match downloaded {
        Ok(DownloadedRelease::File(bytes)) => {
            record_success(state, model.id).await;
            bytes
        }
        Ok(DownloadedRelease::Magnet(_)) => {
            record_rejected(
                state,
                source,
                indexer,
                release,
                &guid,
                "the indexer returned a magnet link instead of a torrent file",
                None,
                None,
                None,
                None,
            )
            .await;
            return CandidateOutcome::Checked;
        }
        Err(error) => {
            let failure = IndexerFailure::from_indexer(&error);
            record_failure(state, model.id, &failure).await;
            tracing::warn!(indexer = %model.name, message = %failure.message, "cross-seed release file fetch failed");
            return CandidateOutcome::Checked;
        }
    };
    let meta = match torrent_file::parse(&bytes) {
        Ok(meta) => meta,
        Err(error) => {
            record_rejected(
                state,
                source,
                indexer,
                release,
                &guid,
                &format!("the answer is not a torrent file: {error}"),
                None,
                None,
                None,
                None,
            )
            .await;
            return CandidateOutcome::Checked;
        }
    };
    let target_hash = meta.info_hash.clone();
    if target_hash == source_hash {
        record_rejected(
            state,
            source,
            indexer,
            release,
            &guid,
            "the release is the same torrent as the source",
            Some(target_hash.as_str()),
            None,
            None,
            None,
        )
        .await;
        return CandidateOutcome::Checked;
    }
    if source.client_hashes.contains(&target_hash) {
        record_rejected(
            state,
            source,
            indexer,
            release,
            &guid,
            "the torrent is already in the client",
            Some(target_hash.as_str()),
            None,
            None,
            None,
        )
        .await;
        return CandidateOutcome::Checked;
    }
    let local_content = source.local_content.clone();
    let meta_for_match = meta.clone();
    let matched = tokio::task::spawn_blocking(move || {
        torrent_match::match_torrent(&meta_for_match, Path::new(&local_content))
    })
    .await;
    let matched = match matched {
        Ok(Ok(matched)) => matched,
        Ok(Err(error)) => {
            record_rejected(
                state,
                source,
                indexer,
                release,
                &guid,
                &format!("the torrent could not be matched: {error}"),
                Some(target_hash.as_str()),
                None,
                None,
                None,
            )
            .await;
            return CandidateOutcome::Checked;
        }
        Err(error) => {
            record_rejected(
                state,
                source,
                indexer,
                release,
                &guid,
                &format!("the match task failed: {error}"),
                Some(target_hash.as_str()),
                None,
                None,
                None,
            )
            .await;
            return CandidateOutcome::Checked;
        }
    };
    if !matched.can_continue() {
        let reason = match matched.kind {
            MatchKind::Partial => "the torrent is only a partial match".to_owned(),
            MatchKind::NoMatch => "no torrent file matched the source files".to_owned(),
            kind => format!("the torrent match is {kind}"),
        };
        let match_kind = matched.kind.to_string();
        record_rejected(
            state,
            source,
            indexer,
            release,
            &guid,
            &reason,
            Some(target_hash.as_str()),
            None,
            Some(match_kind.as_str()),
            None,
        )
        .await;
        return CandidateOutcome::Checked;
    }
    let remote_content = {
        let direct = source.torrent.content_path.trim();
        if direct.is_empty() {
            source.download.content_path.as_deref().unwrap_or("").trim()
        } else {
            direct
        }
    };
    let local_is_file = tokio::fs::symlink_metadata(Path::new(&source.local_content))
        .await
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false);
    let remote_holder = if local_is_file {
        crate::import_sources::remote_parent(remote_content)
            .unwrap_or_else(|| remote_content.to_owned())
    } else {
        remote_content.to_owned()
    };
    let local_holder = if local_is_file {
        Path::new(&source.local_content)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(&source.local_content))
    } else {
        PathBuf::from(&source.local_content)
    };
    let match_kind = matched.kind.to_string();
    let (save_path_remote, hardlink_target) = match matched.kind {
        MatchKind::Exact => (remote_holder, None),
        MatchKind::Renamed => {
            let base_remote = if local_is_file {
                remote_holder.clone()
            } else {
                crate::import_sources::remote_parent(&remote_holder)
                    .unwrap_or_else(|| remote_holder.clone())
            };
            let base_local = if local_is_file {
                local_holder.clone()
            } else {
                local_holder
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| local_holder.clone())
            };
            let remote_target = crate::import_sources::remote_join(
                &base_remote,
                &[".cross-seed", target_hash.as_str()],
            );
            if let Some(remote_path) = source.client.remote_path.as_deref()
                && !remote_is_inside(&remote_target, remote_path)
            {
                record_rejected(
                    state,
                    source,
                    indexer,
                    release,
                    &guid,
                    "the renamed files would be stored outside the client's mapped path",
                    Some(target_hash.as_str()),
                    Some(remote_target.as_str()),
                    Some("renamed"),
                    None,
                )
                .await;
                return CandidateOutcome::Checked;
            }
            let local_target = base_local.join(".cross-seed").join(&target_hash);
            (remote_target, Some(local_target))
        }
        _ => unreachable!("only exact and renamed matches continue"),
    };
    let is_tv = source.download.show_id.is_some();
    let cached = cached_release(
        source.download.indexer_id.unwrap_or(0),
        is_tv,
        indexer,
        &release.title,
        release.minimum_ratio,
        release.minimum_seed_time_seconds,
        Some(release.indexer_flags.as_slice()),
    );
    let obligation = grab_seed_obligation(state, &cached, Some(indexer)).await;
    let inserted = db::cross_seeds::insert_checked(
        &state.db,
        new_cross_seed(
            source,
            indexer,
            release,
            &guid,
            "adding",
            None,
            Some(target_hash.clone()),
            Some(save_path_remote.clone()),
            Some(match_kind.as_str()),
            obligation,
        ),
    )
    .await;
    let row = match inserted {
        Ok(Some(row)) => row,
        Ok(None) => return CandidateOutcome::Checked,
        Err(error) => {
            tracing::warn!(%error, "cross-seed could not record the checked release");
            return CandidateOutcome::Checked;
        }
    };
    if let Some(target) = hardlink_target.as_ref() {
        let matched_for_link = matched;
        let target_for_link = target.clone();
        let linked = tokio::task::spawn_blocking(move || {
            torrent_match::hardlink_renamed(&matched_for_link, &target_for_link)
        })
        .await;
        let linked = match linked {
            Ok(result) => result,
            Err(error) => Err(torrent_match::LinkError::Io {
                source: None,
                target: target.clone(),
                error: std::io::Error::other(error),
            }),
        };
        if let Err(error) = linked {
            let reason = format!("the renamed files could not be hardlinked: {error}");
            mark_row(state, row.id, "rejected", Some(&reason)).await;
            return CandidateOutcome::Checked;
        }
    }
    let qb = match connect(state, &source.client) {
        Ok(ConnectedClient::Qbittorrent(qb)) => qb,
        Ok(ConnectedClient::Sabnzbd(_)) => {
            cleanup_hardlinked_folder(hardlink_target.clone()).await;
            mark_row(
                state,
                row.id,
                "failed",
                Some("the download client is not qBittorrent"),
            )
            .await;
            return CandidateOutcome::Checked;
        }
        Err(problem) => {
            mark_row(state, row.id, "adding", Some(&problem.title)).await;
            return CandidateOutcome::Checked;
        }
    };
    let tag = crate::cross_seed_settings::tag(state)
        .await
        .unwrap_or_else(|_| CROSS_SEED_TAG.to_owned());
    let tags = [tag];
    let existing = ExistingTorrent {
        save_path: &save_path_remote,
        category: &source.client.category,
        tags: &tags,
        content_layout: ContentLayout::NoSubfolder,
        start: true,
    };
    let filename = torrent_filename(&release.title);
    // Hold the client lock only for the stopped upload and the listing, so a
    // grab or delete is not blocked while qBittorrent rechecks the files.
    let upload = {
        let _client_guard = state
            .grabs
            .acquire(&client_lock_key(source.client.id))
            .await;
        qb.add_existing_stopped(&filename, &bytes, &target_hash, &existing)
            .await
    };
    let succeeded = upload.is_ok();
    crate::indexer_history::record_grab(
        &state.indexer_history,
        Some(model.id),
        &model.name,
        db::indexer_history::Source::Automatic,
        started,
        succeeded,
    );
    let listed_hash = match upload {
        Ok(hash) => hash,
        Err(error) if is_final_upload_error(&error) => {
            cleanup_if_client_lacks(&qb, &target_hash, hardlink_target.as_deref()).await;
            mark_row(state, row.id, "rejected", Some(&error.to_string())).await;
            return CandidateOutcome::Checked;
        }
        Err(error) => {
            tracing::warn!(
                cross_seed_id = row.id,
                %error,
                "cross-seed add will retry a temporary client error"
            );
            mark_row(state, row.id, "adding", Some(&error.to_string())).await;
            return CandidateOutcome::Checked;
        }
    };
    match qb
        .settle_existing(&source.client.category, &listed_hash, true)
        .await
    {
        Ok(Some(RecheckResult::Complete { .. })) => {
            apply_seed_goals(&qb, &target_hash, model, &cached).await;
            mark_row(state, row.id, "seeding", None).await;
            CandidateOutcome::Added
        }
        Ok(Some(RecheckResult::Incomplete { progress })) => {
            apply_seed_goals(&qb, &target_hash, model, &cached).await;
            let reason = format!("the recheck left the torrent at {:.0}%", progress * 100.0);
            mark_row(state, row.id, "incomplete", Some(&reason)).await;
            CandidateOutcome::Checked
        }
        Ok(None) => {
            match cleanup_if_client_lacks(&qb, &target_hash, hardlink_target.as_deref()).await {
                TorrentPresence::Absent => {
                    if let Err(error) = db::cross_seeds::delete(&state.db, row.id).await {
                        tracing::warn!(
                            cross_seed_id = row.id,
                            %error,
                            "could not delete the cross-seed row whose torrent is missing"
                        );
                    }
                }
                TorrentPresence::Elsewhere => {
                    mark_row(
                        state,
                        row.id,
                        "failed",
                        Some("the torrent is in another category"),
                    )
                    .await;
                }
                TorrentPresence::Unknown => {
                    mark_row(
                        state,
                        row.id,
                        "adding",
                        Some("could not verify the torrent in the client"),
                    )
                    .await;
                }
            }
            CandidateOutcome::Checked
        }
        Err(error) if is_final_release_error(&error) => {
            cleanup_if_client_lacks(&qb, &target_hash, hardlink_target.as_deref()).await;
            mark_row(state, row.id, "rejected", Some(&error.to_string())).await;
            CandidateOutcome::Checked
        }
        Err(error) => {
            tracing::warn!(
                cross_seed_id = row.id,
                %error,
                "cross-seed recheck will retry a temporary client error"
            );
            mark_row(state, row.id, "adding", Some(&error.to_string())).await;
            CandidateOutcome::Checked
        }
    }
}

fn release_guid(release: &IndexerRelease) -> String {
    if !release.guid.trim().is_empty() {
        release.guid.clone()
    } else if let Some(hash) = &release.info_hash {
        hash.clone()
    } else {
        release.title.clone()
    }
}

fn cached_release(
    indexer_id: i32,
    is_tv: bool,
    indexer: &db::indexers::Indexer,
    title: &str,
    minimum_ratio: Option<f64>,
    minimum_seed_time_seconds: Option<i64>,
    indexer_flags: Option<&[i32]>,
) -> CachedRelease {
    let target = if is_tv {
        CachedTarget::Tv {
            show_id: 0,
            episode_ids: Vec::new(),
            quality_profile_id: 0,
            show_profile_id: None,
        }
    } else {
        CachedTarget::Movie {
            movie_id: 0,
            movie_profile_id: 0,
        }
    };
    CachedRelease {
        target,
        indexer_id,
        indexer_name: indexer.model.name.clone(),
        guid: String::new(),
        title: title.to_owned(),
        indexer_flags: indexer_flags.unwrap_or(&[]).to_vec(),
        minimum_ratio,
        minimum_seed_time_seconds,
        download_url: None,
        magnet_url: None,
        info_hash: None,
        size: None,
        quality_id: 0,
        custom_format_score: 0,
        protocol: "torrent".to_owned(),
        accepted: true,
        group: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn new_cross_seed(
    source: &SourceSnapshot,
    indexer: &db::indexers::Indexer,
    release: &IndexerRelease,
    guid: &str,
    state: &str,
    reason: Option<&str>,
    target_info_hash: Option<String>,
    target_save_path: Option<String>,
    match_kind: Option<&str>,
    seed_obligation: Option<SeedObligation>,
) -> db::cross_seeds::NewCrossSeed {
    db::cross_seeds::NewCrossSeed {
        download_client_id: Some(source.client.id),
        source_download_id: Some(source.download.id),
        source_indexer_id: source.download.indexer_id,
        target_indexer_id: Some(indexer.model.id),
        source_hash: source.download.client_download_id.to_ascii_lowercase(),
        source_release_title: source.download.release_title.clone(),
        target_indexer_name: indexer.model.name.clone(),
        target_guid: guid.to_owned(),
        target_release_title: release.title.clone(),
        target_info_hash,
        target_save_path,
        match_kind: match_kind.map(str::to_owned),
        state: state.to_owned(),
        reason: reason.map(str::to_owned),
        seed_obligation,
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_rejected(
    state: &AppState,
    source: &SourceSnapshot,
    indexer: &db::indexers::Indexer,
    release: &IndexerRelease,
    guid: &str,
    reason: &str,
    target_info_hash: Option<&str>,
    target_save_path: Option<&str>,
    match_kind: Option<&str>,
    seed_obligation: Option<SeedObligation>,
) {
    let new = new_cross_seed(
        source,
        indexer,
        release,
        guid,
        "rejected",
        Some(reason),
        target_info_hash.map(str::to_owned),
        target_save_path.map(str::to_owned),
        match_kind,
        seed_obligation,
    );
    if let Err(error) = db::cross_seeds::insert_checked(&state.db, new).await {
        tracing::warn!(%error, "cross-seed could not record a rejected release");
    }
}

fn torrent_filename(title: &str) -> String {
    let stem: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '.'
            }
        })
        .take(120)
        .collect();
    let stem = stem.trim_matches('.').trim();
    let stem = if stem.is_empty() { "release" } else { stem };
    format!("{stem}.torrent")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(indexer_id: i32) -> (i32, String, Vec<IndexerRelease>) {
        (indexer_id, format!("Indexer {indexer_id}"), Vec::new())
    }

    async fn add_indexer(state: &AppState, name: &str, cross_seed: bool) -> i32 {
        db::indexers::create(
            &state.db,
            db::indexers::Values {
                name: name.to_owned(),
                kind: "torznab".to_owned(),
                url: format!("http://{name}.test/api"),
                api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("key")),
                categories: serde_json::json!([2000]),
                tv_categories: serde_json::json!([]),
                priority: 25,
                proxy_id: None,
                enabled: true,
                enable_rss: true,
                enable_automatic_search: true,
                enable_interactive_search: true,
                enable_cross_seed: cross_seed,
                minimum_delay_seconds: 0,
                query_limit: 0,
                query_limit_period: "day".to_owned(),
                grab_limit: 0,
                grab_limit_period: "day".to_owned(),
                request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
                minimum_seeders: None,
                seed_ratio: None,
                seed_time_minutes: None,
                season_pack_seed_time_minutes: None,
                seed_rule: "both".into(),
                prefer_magnet: true,
                definition_id: None,
                settings: serde_json::json!({}),
                tags: Vec::new(),
            },
        )
        .await
        .unwrap()
        .model
        .id
    }

    #[tokio::test]
    async fn rss_queues_every_target_indexer_in_one_run() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let mut targets = Vec::new();
        for index in 0..12 {
            targets.push(add_indexer(&state, &format!("target-{index}"), true).await);
        }
        let other = add_indexer(&state, "not-a-target", false).await;
        let mut feeds: Vec<_> = targets.iter().map(|id| feed(*id)).collect();
        feeds.push(feed(other));

        trigger_rss(&state, feeds).await;

        let pending = state.cross_seed_trigger.take().expect("queued feeds");
        assert_eq!(pending.rss.len(), 12);
        for id in targets {
            assert!(pending.rss.iter().any(|feed| feed.0 == id), "{id}");
        }
        assert!(pending.rss.iter().all(|feed| feed.0 != other));
    }

    #[tokio::test]
    async fn rss_keeps_only_the_newest_four_runs_of_one_indexer() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let indexer_id = add_indexer(&state, "target", true).await;
        for run in 1..=5 {
            trigger_rss(&state, vec![(indexer_id, format!("run {run}"), Vec::new())]).await;
        }

        let pending = state.cross_seed_trigger.take().expect("queued feeds");
        let names: Vec<&str> = pending.rss.iter().map(|feed| feed.1.as_str()).collect();
        assert_eq!(names, vec!["run 2", "run 3", "run 4", "run 5"]);
    }

    #[tokio::test]
    async fn trigger_rss_skips_when_no_indexer_has_cross_seed_on() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        trigger_rss(&state, vec![feed(1)]).await;
        assert!(state.cross_seed_trigger.take().is_none());
    }

    #[tokio::test]
    async fn trigger_rss_skips_when_cross_seeding_is_disabled() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let indexer_id = add_indexer(&state, "target", true).await;
        db::settings::set_bool(&state.db, crate::cross_seed_settings::ENABLED_KEY, false)
            .await
            .unwrap();
        trigger_rss(&state, vec![feed(indexer_id)]).await;
        assert!(state.cross_seed_trigger.take().is_none());
    }

    #[tokio::test]
    async fn trigger_scan_all_queues_a_full_scan() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        trigger_scan_all(&state);
        let pending = state.cross_seed_trigger.take().expect("queued scan");
        assert!(pending.scan_all);
    }

    #[test]
    fn final_errors_distinguish_upload_from_settle() {
        assert!(is_final_upload_error(&QbError::Rejected));
        assert!(is_final_upload_error(&QbError::Release("no".into())));
        assert!(!is_final_release_error(&QbError::Rejected));
        assert!(is_final_release_error(&QbError::Release("no".into())));
    }

    #[test]
    fn remote_paths_must_be_strictly_inside_the_mapping() {
        assert!(remote_is_inside(
            r"D:\downloads\a\.cross-seed\x",
            r"D:\downloads"
        ));
        assert!(!remote_is_inside(r"D:\.cross-seed\x", r"D:\downloads"));
        assert!(!remote_is_inside(r"D:\downloads", r"D:\downloads"));
        assert!(remote_is_inside("/downloads/.cross-seed/x", "/downloads"));
        assert!(!remote_is_inside("/.cross-seed/x", "/downloads"));
        assert!(remote_is_inside("/.cross-seed/x", "/"));
    }

    const HASH: &str = "a805d0e7b651acc7a53443c25e96ca80e1c41e30";

    #[test]
    fn cleanup_removes_only_hardlinked_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mkv");
        std::fs::write(&source, b"data").unwrap();
        let target = dir.path().join(".cross-seed").join(HASH);
        std::fs::create_dir_all(&target).unwrap();
        let linked = target.join("linked.mkv");
        std::fs::hard_link(&source, &linked).unwrap();
        let plain = target.join("plain.txt");
        std::fs::write(&plain, b"keep").unwrap();

        remove_hardlinked_folder(&target).unwrap();
        assert!(source.is_file(), "the source file must stay");
        #[cfg(unix)]
        {
            assert!(!linked.exists());
            assert!(plain.exists(), "a file this code did not link must stay");
            assert!(target.exists(), "a non-empty folder must stay");
        }
        #[cfg(windows)]
        {
            assert!(!target.exists());
            assert!(source.is_file());
        }
    }

    #[test]
    fn cleanup_refuses_paths_outside_cross_seed_hash_folders() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mkv");
        std::fs::write(&source, b"data").unwrap();
        let bad_parent = dir.path().join("links").join(HASH);
        std::fs::create_dir_all(&bad_parent).unwrap();
        let linked = bad_parent.join("linked.mkv");
        std::fs::hard_link(&source, &linked).unwrap();
        assert!(remove_hardlinked_folder(&bad_parent).is_err());
        assert!(linked.is_file(), "a wrong parent folder is refused");

        let bad_name = dir.path().join(".cross-seed").join("short");
        std::fs::create_dir_all(&bad_name).unwrap();
        let linked = bad_name.join("linked.mkv");
        std::fs::hard_link(&source, &linked).unwrap();
        assert!(remove_hardlinked_folder(&bad_name).is_err());
        assert!(linked.is_file(), "a non-hash folder name is refused");

        let uppercase = dir
            .path()
            .join(".cross-seed")
            .join(HASH.to_ascii_uppercase());
        std::fs::create_dir_all(&uppercase).unwrap();
        let linked = uppercase.join("linked.mkv");
        std::fs::hard_link(&source, &linked).unwrap();
        assert!(remove_hardlinked_folder(&uppercase).is_err());
        assert!(linked.is_file(), "an uppercase hash is refused");
    }
}
