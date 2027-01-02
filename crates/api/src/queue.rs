//! Activity queue (`GET /api/v1/queue`, `DELETE /api/v1/queue/{id}`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use db::entities::download_clients;
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::permission::Permission;
use unseenarr_core::qbittorrent::Torrent;
use unseenarr_core::sabnzbd::QueueItem as SabSlot;
use unseenarr_core::seed_obligation::SeedObligation;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{
    QueueManage, QueueRead, Require, allowed_root_folders, ensure_root_folder_access,
};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::download_clients::{ConnectedClient, connect, qb_error, sab_error};
use crate::error::Problem;

/// qBittorrent reports `8640000` (100 days) when the ETA is unknown.
const QB_UNKNOWN_ETA: i64 = 8_640_000;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: i32,
    /// Set for a movie download, `null` for a show download.
    pub movie_id: Option<i32>,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    /// Set for a show download, `null` for a movie download.
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    /// Episodes a show download covers; empty for a movie download.
    pub episode_ids: Vec<i32>,
    pub movie_profile_id: Option<i32>,
    pub download_client_id: Option<i32>,
    pub download_client_name: Option<String>,
    pub release_title: String,
    pub quality_id: i32,
    pub custom_format_score: i32,
    pub size: i64,
    /// Progress from `0.0` to `1.0`.
    pub progress: f64,
    /// Download speed in bytes per second.
    pub speed: i64,
    /// Estimated seconds remaining, or null when unknown.
    pub eta: Option<i64>,
    /// `queued`, `downloading`, `paused`, `completed`, `importing`, `importFailed`.
    pub state: String,
    pub error: Option<String>,
    /// Stable code for a failed import: `pathMissing`, `diskFull`,
    /// `collision`, `noVideo` or `other`. Null unless the import failed.
    pub failure_reason: Option<String>,
    pub grabbed_at: String,
    /// Cross-seeded torrents matched from this download, in insertion order.
    pub related_cross_seeds: Vec<QueueRelatedCrossSeed>,
}

/// A cross-seeded target torrent related to an active download.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueRelatedCrossSeed {
    pub id: i32,
    pub source_download_id: Option<i32>,
    pub release_title: String,
    pub indexer_id: Option<i32>,
    pub indexer_name: String,
    /// `adding`, `seeding`, `incomplete`, `rejected` or `failed`.
    pub state: String,
    pub reason: Option<String>,
    pub match_kind: Option<String>,
    pub torrent_hash: Option<String>,
    pub save_path: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct RemoveQueueQuery {
    /// Also delete the item and its files from the download client (default true). The item is left in the client when an imported download owns the same client item instance; an older imported row does not keep an item a later grab added after listing it absent (`downloads.client_item_added`).
    #[serde(default = "default_true")]
    pub remove_from_client: bool,
    /// Add the release to the blocklist of its movie or show so it is not grabbed again (default false).
    #[serde(default)]
    pub blocklist: bool,
    /// Confirm removing the queue row when its torrent still has an open
    /// seeding obligation (default false). A removal without it answers 409
    /// `seeding_obligation`.
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone)]
pub(crate) struct LiveStatus {
    pub(crate) progress: f64,
    pub(crate) speed: i64,
    pub(crate) eta: Option<i64>,
    pub(crate) state: Option<&'static str>,
}

/// Client fields that affect the live status it reports. A change to any of
/// them refetches instead of serving statuses cached for the old configuration.
#[derive(Clone, PartialEq, Eq)]
struct ClientCacheFingerprint {
    kind: String,
    url: String,
    username: Option<String>,
    password: Option<String>,
    api_key: Option<String>,
    category: String,
}

impl ClientCacheFingerprint {
    fn of(client: &download_clients::Model) -> Self {
        Self {
            kind: client.kind.clone(),
            url: client.url.clone(),
            username: client.username.clone(),
            password: client.password.clone(),
            api_key: client.api_key.clone(),
            category: client.category.clone(),
        }
    }
}

struct CachedClientStatuses {
    fingerprint: ClientCacheFingerprint,
    fetched_at: std::time::Instant,
    statuses: HashMap<String, LiveStatus>,
}

type ClientCacheSlot = Arc<tokio::sync::Mutex<Option<CachedClientStatuses>>>;

/// Live client statuses reused by the compat queue reads for the configured
/// refresh interval, so a polling companion cannot hammer the download clients.
/// Each client has its own slot and lock, so one slow client does not delay
/// the poll for another.
#[derive(Clone, Default)]
pub(crate) struct LiveStatusCache {
    inner: Arc<tokio::sync::Mutex<HashMap<i32, ClientCacheSlot>>>,
}

impl LiveStatusCache {
    /// The slot for `client_id`, created when the client is first seen.
    async fn slot(&self, client_id: i32) -> ClientCacheSlot {
        let mut cache = self.inner.lock().await;
        Arc::clone(
            cache
                .entry(client_id)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
        )
    }
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "queue");
    Problem::internal()
}

fn map_qb_state(raw: &str) -> Option<&'static str> {
    match raw {
        "pausedDL" | "stoppedDL" => Some("paused"),
        "queuedDL" | "allocating" | "metaDL" | "forcedMetaDL" => Some("queued"),
        "downloading" | "forcedDL" | "stalledDL" | "moving" | "checkingDL" | "checkingUP"
        | "checkingResumeData" => Some("downloading"),
        "uploading" | "stalledUP" | "pausedUP" | "stoppedUP" | "queuedUP" | "forcedUP" => {
            Some("completed")
        }
        _ => None,
    }
}

/// qBittorrent states where the bytes are there but the files are still being
/// checked or moved. Progress does not move, so like SABnzbd post-processing
/// they stay `Downloading`, are not completed, and the stall clock does not
/// run (docs/06-state-machines.md, "Download").
pub(crate) fn qb_post_processing(raw: &str) -> bool {
    matches!(
        raw,
        "moving" | "checkingUP" | "checkingDL" | "checkingResumeData"
    )
}

/// SABnzbd statuses for work after the bytes arrive. The percentage stays
/// at 100 during these phases, so their time does not count as a stall
/// (docs/06-state-machines.md, "Download").
pub(crate) fn sab_post_processing(raw: &str) -> bool {
    matches!(
        raw,
        "Verifying"
            | "QuickCheck"
            | "Repairing"
            | "Extracting"
            | "Unpacking"
            | "Moving"
            | "Running"
            | "Postprocessing"
    )
}

fn map_sab_state(raw: &str) -> Option<&'static str> {
    match raw {
        "Paused" => Some("paused"),
        "Queued" => Some("queued"),
        "Downloading" | "Fetching" | "Grabbing" | "Verifying" | "Repairing" | "Extracting"
        | "QuickCheck" | "Moving" | "Running" | "Unpacking" | "Postprocessing" => {
            Some("downloading")
        }
        _ => None,
    }
}

pub(crate) fn status_from_torrent(torrent: &Torrent) -> LiveStatus {
    let eta = (torrent.eta >= 0 && torrent.eta < QB_UNKNOWN_ETA).then_some(torrent.eta);
    LiveStatus {
        progress: torrent.progress.clamp(0.0, 1.0),
        speed: torrent.dlspeed.max(0),
        eta,
        state: map_qb_state(&torrent.state),
    }
}

pub(crate) fn status_from_sab(slot: &SabSlot) -> LiveStatus {
    let pct = slot.percentage.trim().parse::<f64>().unwrap_or(0.0);
    LiveStatus {
        progress: (pct / 100.0).clamp(0.0, 1.0),
        speed: 0,
        eta: None,
        state: map_sab_state(&slot.status),
    }
}

async fn cached_client_statuses(
    state: &AppState,
    model: &download_clients::Model,
    ttl: Duration,
) -> HashMap<String, LiveStatus> {
    let slot = state.live_status_cache.slot(model.id).await;
    // Hold only this client's slot lock across the fetch so concurrent queue
    // reads coalesce into one poll for it without blocking other clients.
    let mut slot = slot.lock().await;
    let fingerprint = ClientCacheFingerprint::of(model);
    if let Some(cached) = slot.as_ref()
        && cached.fingerprint == fingerprint
        && cached.fetched_at.elapsed() < ttl
    {
        return cached.statuses.clone();
    }
    let statuses = fetch_client_statuses(state, model).await;
    *slot = Some(CachedClientStatuses {
        fingerprint,
        fetched_at: std::time::Instant::now(),
        statuses: statuses.clone(),
    });
    statuses
}

async fn fetch_client_statuses(
    state: &AppState,
    client: &download_clients::Model,
) -> HashMap<String, LiveStatus> {
    let connected = match connect(state, client) {
        Ok(connected) => connected,
        Err(problem) => {
            tracing::warn!(
                client_id = client.id,
                code = %problem.code,
                "queue: unable to connect to download client"
            );
            return HashMap::new();
        }
    };

    match connected {
        ConnectedClient::Qbittorrent(qb) => match qb.torrents(&client.category).await {
            Ok(torrents) => torrents
                .into_iter()
                .map(|torrent| {
                    let status = status_from_torrent(&torrent);
                    (torrent.hash, status)
                })
                .collect(),
            Err(error) => {
                tracing::warn!(client_id = client.id, %error, "queue: qBittorrent poll failed");
                HashMap::new()
            }
        },
        ConnectedClient::Sabnzbd(sab) => match sab.queue(&client.category).await {
            Ok(slots) => slots
                .into_iter()
                .map(|slot| {
                    let status = status_from_sab(&slot);
                    (slot.nzo_id, status)
                })
                .collect(),
            Err(error) => {
                tracing::warn!(client_id = client.id, %error, "queue: SABnzbd poll failed");
                HashMap::new()
            }
        },
    }
}

/// Active downloads in the queue, enriched with live progress from each client.
#[utoipa::path(
    get,
    path = "/api/v1/queue",
    tag = "queue",
    responses(
        (status = 200, description = "Active downloads", body = Vec<QueueItem>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_queue(
    caller: Require<QueueRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<QueueItem>>, Problem> {
    let allowed = allowed_root_folders(&state, &caller, Permission::QueueRead).await?;
    let rows = db::downloads::list_active(&state.db)
        .await
        .map_err(failed)?;
    let rows: Vec<_> = match allowed {
        None => rows,
        Some(allowed) => rows
            .into_iter()
            .filter(|row| allowed.contains(&row.root_folder_id))
            .collect(),
    };

    Ok(Json(active_queue_items(&state, rows).await))
}

/// Active downloads enriched with live progress from each client. Shared by
/// the native queue and the compatibility queue reads.
pub(crate) async fn active_queue_items(
    state: &AppState,
    rows: Vec<db::downloads::QueuedDownload>,
) -> Vec<QueueItem> {
    active_queue_items_with(state, rows, false).await
}

/// The same queue items with live client statuses cached for the compat
/// refresh interval (`compat.refresh_interval_seconds`).
pub(crate) async fn active_queue_items_compat(
    state: &AppState,
    rows: Vec<db::downloads::QueuedDownload>,
) -> Vec<QueueItem> {
    active_queue_items_with(state, rows, true).await
}

async fn active_queue_items_with(
    state: &AppState,
    rows: Vec<db::downloads::QueuedDownload>,
    cache_statuses: bool,
) -> Vec<QueueItem> {
    // Fetch live status once per distinct download client referenced by active rows.
    let mut clients: HashMap<i32, download_clients::Model> = HashMap::new();
    for row in &rows {
        if let Some(client) = &row.client {
            clients.entry(client.id).or_insert_with(|| client.clone());
        }
    }

    let source_ids: Vec<i32> = rows.iter().map(|row| row.download.id).collect();
    let related = match db::cross_seeds::list_for_source_downloads(&state.db, &source_ids).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "queue could not list related cross-seeds");
            Vec::new()
        }
    };
    let mut related_by_source: HashMap<i32, Vec<QueueRelatedCrossSeed>> = HashMap::new();
    for row in related {
        let Some(source_id) = row.source_download_id else {
            continue;
        };
        related_by_source
            .entry(source_id)
            .or_default()
            .push(QueueRelatedCrossSeed {
                id: row.id,
                source_download_id: row.source_download_id,
                release_title: row.target_release_title,
                indexer_id: row.target_indexer_id,
                indexer_name: row.target_indexer_name,
                state: row.state,
                reason: row.reason,
                match_kind: row.match_kind,
                torrent_hash: row.target_info_hash,
                save_path: row.target_save_path,
            });
    }

    let ttl = if cache_statuses {
        crate::downloads::compat_refresh_interval(state).await
    } else {
        Duration::ZERO
    };
    let mut live_by_client: HashMap<i32, HashMap<String, LiveStatus>> = HashMap::new();
    for (client_id, model) in clients {
        let statuses = if ttl.is_zero() {
            fetch_client_statuses(state, &model).await
        } else {
            cached_client_statuses(state, &model, ttl).await
        };
        live_by_client.insert(client_id, statuses);
    }

    rows.into_iter()
        .map(|row| {
            let dl = row.download;
            let related_cross_seeds = related_by_source.remove(&dl.id).unwrap_or_default();
            let live = dl.download_client_id.and_then(|client_id| {
                let client = row.client.as_ref()?;
                let key = db::downloads::client_item_key(&client.kind, &dl.client_download_id);
                live_by_client.get(&client_id)?.get(&key)
            });

            let default_progress = if matches!(dl.state.as_str(), "completed" | "importing") {
                1.0
            } else {
                0.0
            };

            let (progress, speed, eta, effective_state) = match live {
                Some(status) => {
                    let effective_state =
                        if matches!(dl.state.as_str(), "importing" | "importFailed") {
                            dl.state.clone()
                        } else {
                            status
                                .state
                                .map(str::to_owned)
                                .unwrap_or_else(|| dl.state.clone())
                        };
                    (status.progress, status.speed, status.eta, effective_state)
                }
                None => (default_progress, 0, None, dl.state),
            };

            let failure = (effective_state == "importFailed").then(|| {
                let reason =
                    crate::importer::FailureReason::of(dl.error.as_deref().unwrap_or_default());
                (
                    reason.code().to_owned(),
                    dl.error
                        .clone()
                        .unwrap_or_else(|| reason.message().to_owned()),
                )
            });
            let (error, failure_reason) = match failure {
                Some((reason, error)) => (Some(error), Some(reason)),
                None => (dl.error, None),
            };

            QueueItem {
                id: dl.id,
                movie_id: row.movie_id,
                movie_title: row.movie_id.map(|_| row.title.clone()),
                movie_year: row.movie_id.map(|_| row.year),
                show_id: row.show_id,
                show_title: row.show_id.map(|_| row.title.clone()),
                episode_ids: row.episode_ids.clone(),
                movie_profile_id: dl.movie_profile_id,
                download_client_id: dl.download_client_id,
                download_client_name: row.client.map(|c| c.name),
                release_title: dl.release_title,
                quality_id: dl.quality_id,
                custom_format_score: dl.custom_format_score,
                size: dl.size,
                progress,
                speed,
                eta,
                state: effective_state,
                error,
                failure_reason,
                grabbed_at: dl.grabbed_at,
                related_cross_seeds,
            }
        })
        .collect()
}

/// Removes an active download from the queue, optionally deleting it from the
/// download client and/or adding its release to the blocklist. A client item
/// shared with an imported download is left in the client.
#[utoipa::path(
    delete,
    path = "/api/v1/queue/{id}",
    tag = "queue",
    params(
        ("id" = i32, Path, description = "Download id"),
        RemoveQueueQuery,
    ),
    responses(
        (status = 204, description = "Removed from queue"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such active download", body = Problem),
        (status = 409, description = "A download import is in progress, the stored client credentials cannot be read, or the torrent has an open seeding obligation and `confirm` is not set", body = Problem),
        (status = 502, description = "The download client refused or failed the delete", body = Problem),
    )
)]
pub async fn remove_queue_item(
    caller: Require<QueueManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Query(query): Query<RemoveQueueQuery>,
) -> Result<StatusCode, Problem> {
    let existing = db::downloads::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    if db::downloads::is_final_state(&existing.state) {
        return Err(Problem::not_found());
    }
    let root_folder_id = match (existing.movie_id, existing.show_id) {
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
    let library_id =
        ensure_root_folder_access(&state, &caller, Permission::QueueManage, root_folder_id).await?;

    let RemovedDownload {
        previous,
        removed_from_client,
        open_obligation,
    } = remove_download(
        &state,
        id,
        query.remove_from_client,
        query.blocklist,
        query.confirm,
    )
    .await?;

    // A blocklisting from the queue belongs in the history trail too.
    if query.blocklist
        && let Some(movie_id) = previous.movie_id
    {
        let history = json!({
            "downloadId": id,
            "releaseTitle": previous.release_title,
            "reason": "Removed from queue",
        });
        if let Err(error) =
            db::history::record_blocklisted(&state.db, movie_id, history.to_string()).await
        {
            tracing::warn!(download_id = id, %error, "could not record the blocklisted release in history");
        }
    } else if query.blocklist
        && let Some(show_id) = previous.show_id
    {
        let episodes = db::shows::episodes_of_download(&state.db, id)
            .await
            .unwrap_or_default();
        let history = json!({
            "showId": show_id,
            "episodeIds": episodes.iter().map(|episode| episode.id).collect::<Vec<_>>(),
            "downloadId": id,
            "releaseTitle": previous.release_title,
            "reason": "Removed from queue",
        });
        if let Err(error) = db::history::record_blocklisted_show(
            &state.db,
            Some(show_id),
            episodes.first().map(|episode| episode.id),
            history.to_string(),
        )
        .await
        {
            tracing::warn!(download_id = id, %error, "could not record the blocklisted release in history");
        }
    }

    let mut data = json!({
        "releaseTitle": previous.release_title,
        "removeFromClient": removed_from_client,
        "removeFromClientRequested": query.remove_from_client,
        "clientItemKept": query.remove_from_client
            && previous.download_client_id.is_some()
            && !removed_from_client,
        "blocklist": query.blocklist,
        "confirmed": query.confirm,
        "seedObligationOpen": open_obligation.is_some(),
    });
    if let Some(OpenSeedObligation::Stored(obligation)) = &open_obligation {
        data["seedObligation"] = serde_json::to_value(obligation).unwrap_or_default();
    }
    let event = Event::new("queue.removed")
        .target("download", id)
        .data(data);
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;

    state.publish_download_state_changed_in_library(id, &previous.state, "removed", library_id);

    Ok(StatusCode::NO_CONTENT)
}

/// An open seeding obligation that blocks an unconfirmed manual removal.
#[derive(Debug)]
enum OpenSeedObligation {
    Stored(SeedObligation),
    Unreadable,
}

/// What one manual removal did.
#[derive(Debug)]
struct RemovedDownload {
    previous: db::entities::downloads::Model,
    removed_from_client: bool,
    open_obligation: Option<OpenSeedObligation>,
}

fn seeding_obligation_problem(obligation: &OpenSeedObligation) -> Problem {
    let mut problem = Problem::conflict(
        "seeding_obligation",
        "The torrent still has an open seeding obligation",
    );
    problem.detail = Some(match obligation {
        OpenSeedObligation::Stored(obligation) => format!(
            "The torrent must meet its seeding obligation before removal: {obligation}. Confirm to remove it anyway."
        ),
        OpenSeedObligation::Unreadable => {
            "The stored seeding obligation cannot be read. Confirm to remove it anyway.".to_owned()
        }
    });
    problem
}

/// The open seeding obligation of `download`, when one applies. A stored
/// obligation that cannot be decoded is open. A torrent the client reports
/// as meeting its obligation is not open; an unreachable or missing client
/// leaves the obligation open.
async fn open_seed_obligation(
    state: &AppState,
    download: &db::entities::downloads::Model,
) -> Option<OpenSeedObligation> {
    let obligation = match db::downloads::stored_seed_obligation(download) {
        db::downloads::StoredSeedObligation::None => return None,
        db::downloads::StoredSeedObligation::Present(obligation) => obligation,
        db::downloads::StoredSeedObligation::Unreadable(error) => {
            tracing::error!(
                download_id = download.id,
                %error,
                "stored seeding obligation cannot be decoded; requiring confirmation"
            );
            return Some(OpenSeedObligation::Unreadable);
        }
    };
    let Some(client_id) = download.download_client_id else {
        return Some(OpenSeedObligation::Stored(obligation));
    };
    let Ok(Some(stored)) = db::download_clients::find(&state.db, client_id).await else {
        return Some(OpenSeedObligation::Stored(obligation));
    };
    let client = stored.model;
    if client.kind != "qbittorrent" || !client.enabled {
        return Some(OpenSeedObligation::Stored(obligation));
    }
    let qb = match connect(state, &client) {
        Ok(ConnectedClient::Qbittorrent(qb)) => qb,
        _ => return Some(OpenSeedObligation::Stored(obligation)),
    };
    let key = db::downloads::client_item_key(&client.kind, &download.client_download_id);
    match qb.torrents(&client.category).await {
        Ok(torrents) => torrents
            .iter()
            .find(|torrent| db::downloads::client_item_key(&client.kind, &torrent.hash) == key)
            .filter(|torrent| obligation.is_met_by(torrent))
            .map_or(Some(OpenSeedObligation::Stored(obligation)), |_| None),
        Err(_) => Some(OpenSeedObligation::Stored(obligation)),
    }
}

/// Removes one non-final download from the queue. The import claim keeps a
/// concurrent importer from claiming the row while the client delete runs;
/// the state machine records the `Removed` move after the client answers.
/// The per-client lock stays held until that move commits, so a concurrent
/// grab of the same hash waits and sees the row as `Removed`. The seeding
/// obligation is checked after both locks and on the current row.
async fn remove_download(
    state: &AppState,
    id: i32,
    remove_from_client: bool,
    add_to_blocklist: bool,
    confirm: bool,
) -> Result<RemovedDownload, Problem> {
    let _claim = crate::importer::ImportClaim::try_new(state, id).ok_or_else(|| {
        Problem::conflict(
            "import_in_progress",
            "A download import is already in progress",
        )
    })?;
    let first = db::downloads::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    if db::downloads::is_final_state(&first.state) {
        return Err(Problem::not_found());
    }
    let client_id = if remove_from_client {
        first.download_client_id
    } else {
        None
    };
    let _client_guard = if let Some(client_id) = client_id {
        // Keep this guard until the row is removed so a grab of the same
        // hash cannot see it as active after the client delete succeeded.
        Some(
            state
                .grabs
                .acquire(&crate::grab::client_lock_key(client_id))
                .await,
        )
    } else {
        None
    };
    let existing = db::downloads::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    if db::downloads::is_final_state(&existing.state) {
        return Err(Problem::not_found());
    }
    let open_obligation = open_seed_obligation(state, &existing).await;
    if let Some(obligation) = &open_obligation
        && !confirm
    {
        return Err(seeding_obligation_problem(obligation));
    }
    let mut removed_from_client = false;
    if let Some(client_id) = client_id
        && let Some(stored_client) = db::download_clients::find(&state.db, client_id)
            .await
            .map_err(failed)?
    {
        let model = stored_client.model;
        let rows =
            db::downloads::list_for_client_item(&state.db, client_id, &existing.client_download_id)
                .await
                .map_err(failed)?;
        if db::downloads::client_item_shared(&rows, existing.id) {
            tracing::warn!(
                download_id = id,
                client_id,
                client_download_id = %existing.client_download_id,
                "the client item is shared with an imported download; leaving it in the client"
            );
        } else {
            // Unseenarr removes this item itself, so close the seeding rows
            // first; restore them if the client delete does not happen.
            let saved_rows = db::downloads::seeding_rows_for_client_item(
                &state.db,
                client_id,
                &model.kind,
                &existing.client_download_id,
            )
            .await
            .map_err(failed)?;
            if !saved_rows.is_empty() {
                db::downloads::close_seeding_for_client_item(
                    &state.db,
                    client_id,
                    &model.kind,
                    &existing.client_download_id,
                )
                .await
                .map_err(failed)?;
            }
            let ids = [existing.client_download_id.clone()];
            let deleted = match connect(state, &model) {
                Ok(ConnectedClient::Qbittorrent(qb)) => qb
                    .delete_keeping_shared_files(&model.category, &ids, |_| true)
                    .await
                    .map(|_| ())
                    .map_err(qb_error),
                Ok(ConnectedClient::Sabnzbd(sab)) => sab
                    .delete(&model.category, &ids, true)
                    .await
                    .map(|_| ())
                    .map_err(sab_error),
                Err(problem) => Err(problem),
            };
            if let Err(problem) = deleted {
                if !saved_rows.is_empty()
                    && let Err(error) =
                        db::downloads::restore_seeding_rows(&state.db, &saved_rows).await
                {
                    tracing::error!(
                        download_id = id,
                        client_id,
                        %error,
                        "could not restore seeding rows after a failed client delete"
                    );
                }
                return Err(problem);
            }
            removed_from_client = true;
        }
    }
    let previous =
        db::downloads::mark_removed(&state.db, id, add_to_blocklist, "Removed from queue")
            .await
            .map_err(failed)?
            .ok_or_else(Problem::not_found)?;
    Ok(RemovedDownload {
        previous,
        removed_from_client,
        open_obligation,
    })
}

/// What a manual import retry did.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetryResult {
    pub id: i32,
    /// `imported` or `importFailed`.
    pub state: String,
    pub error: Option<String>,
    /// Stable code for a failed import: `pathMissing`, `diskFull`,
    /// `collision`, `noVideo` or `other`.
    pub failure_reason: Option<String>,
}

/// Retries the import of a download that failed. Only `importFailed` rows can be
/// retried; the import runs again and ends in `imported` or `importFailed`.
#[utoipa::path(
    post,
    path = "/api/v1/queue/{id}/retry",
    tag = "queue",
    params(
        ("id" = i32, Path, description = "Download id"),
    ),
    responses(
        (status = 200, description = "The import ran again", body = RetryResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such download", body = Problem),
        (status = 409, description = "The download is not in `importFailed`", body = Problem),
    )
)]
pub async fn retry_queue_item(
    caller: Require<QueueManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<Json<RetryResult>, Problem> {
    let download = db::downloads::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    if download.state != "importFailed" {
        return Err(Problem::conflict(
            "not_import_failed",
            "Only a download whose import failed can be retried",
        ));
    }
    let (root_folder_id, title) = match (download.movie_id, download.show_id) {
        (Some(movie_id), _) => {
            let movie = db::movies::find(&state.db, movie_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?;
            (movie.model.root_folder_id, movie.model.title.clone())
        }
        (None, Some(show_id)) => {
            let show = db::shows::find(&state.db, show_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?;
            (show.root_folder_id, show.title.clone())
        }
        (None, None) => return Err(Problem::not_found()),
    };
    let library_id =
        ensure_root_folder_access(&state, &caller, Permission::QueueManage, root_folder_id).await?;

    // Hold the claim across the event write and the import so a concurrent
    // retry cannot write to the database while the import transaction runs.
    let _claim = crate::importer::ImportClaim::try_new(&state, id).ok_or_else(|| {
        Problem::conflict(
            "not_import_failed",
            "The download import is already in progress",
        )
    })?;

    let event = Event::new("queue.retried")
        .target("download", id)
        .data(json!({ "releaseTitle": download.release_title }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;

    rerun_import(&state, &download, &title, library_id).await
}

/// Advances a failed import back to `importing` and runs it again. Shared by
/// the retry and the manual match endpoints so both record the same outcome.
/// The caller holds the [`ImportClaim`](crate::importer::ImportClaim).
async fn rerun_import(
    state: &AppState,
    download: &db::entities::downloads::Model,
    movie_title: &str,
    library_id: i32,
) -> Result<Json<RetryResult>, Problem> {
    let id = download.id;
    // Read the settings before claiming the row so a settings failure leaves
    // the download in `importFailed` instead of stuck in `importing`.
    let plan = crate::importer::Plan::load(state).await.map_err(failed)?;
    // The conditional update arbitrates retries against one another.
    let Some((before, after)) = db::downloads::claim_import_retry(&state.db, id)
        .await
        .map_err(failed)?
    else {
        return Err(Problem::conflict(
            "not_import_failed",
            "The download is no longer waiting to be imported",
        ));
    };
    finish_rerun(state, &plan, before, after, movie_title, library_id).await
}

/// Runs an import already claimed by [`rerun_import`] or one of the atomic
/// match claims, and reads the outcome back from the row.
async fn finish_rerun(
    state: &AppState,
    plan: &crate::importer::Plan,
    before: db::entities::downloads::Model,
    after: db::entities::downloads::Model,
    movie_title: &str,
    library_id: i32,
) -> Result<Json<RetryResult>, Problem> {
    let id = after.id;
    state.publish_download_state_changed_in_library(id, &before.state, "importing", library_id);
    crate::downloads::refresh_content_path(state, &after).await;

    crate::importer::attempt(state, plan, &after, movie_title, Some(library_id)).await;

    let after = db::downloads::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let failure_reason = (after.state == "importFailed").then(|| {
        crate::importer::FailureReason::of(after.error.as_deref().unwrap_or_default())
            .code()
            .to_owned()
    });
    Ok(Json(RetryResult {
        id,
        state: after.state,
        error: after.error,
        failure_reason,
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MatchQueueItem {
    /// Movie the download's files belong to. Omit when matching a show.
    #[serde(default)]
    pub movie_id: Option<i32>,
    /// Show the download's files belong to, for a failed show import.
    #[serde(default)]
    pub show_id: Option<i32>,
    /// Episodes each file of a failed show import covers.
    #[serde(default)]
    pub files: Option<Vec<crate::manual_import::QueueMatchFile>>,
    /// Show profile attachment. Defaults to the show's primary profile.
    #[serde(default)]
    pub profile_id: Option<i32>,
}

/// Points a failed download at another movie and retries the import. Only
/// `importFailed` rows can be matched.
#[utoipa::path(
    post,
    path = "/api/v1/queue/{id}/match",
    tag = "queue",
    params(
        ("id" = i32, Path, description = "Download id"),
    ),
    request_body = MatchQueueItem,
    responses(
        (status = 200, description = "The import ran again", body = RetryResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such download or movie", body = Problem),
        (status = 409, description = "The download is not in `importFailed`", body = Problem),
    )
)]
pub async fn match_queue_item(
    caller: Require<QueueManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<MatchQueueItem>,
) -> Result<Json<RetryResult>, Problem> {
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
    if body.show_id.is_some() || body.files.is_some() || body.profile_id.is_some() {
        return match_show_download(caller, state, ip, download, body).await;
    }
    let movie_id = body
        .movie_id
        .ok_or_else(|| Problem::validation("movieId", "is required to match a movie download"))?;
    let current_movie_id = download.movie_id.ok_or_else(Problem::not_found)?;
    let current = db::movies::find(&state.db, current_movie_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::QueueManage,
        current.model.root_folder_id,
    )
    .await?;
    let movie = db::movies::find(&state.db, movie_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::QueueManage,
        movie.model.root_folder_id,
    )
    .await?;
    let Some(profile_id) = movie.profiles.first().map(|profile| profile.id) else {
        return Err(Problem::conflict(
            "no_profile",
            "The movie has no quality profile",
        ));
    };

    // Hold the claim across the writes and the import so a concurrent retry
    // cannot write to the database while the import transaction runs. Read
    // the settings first so a read failure leaves the row in `importFailed`.
    let plan = crate::importer::Plan::load(&state).await.map_err(failed)?;
    let _claim = crate::importer::ImportClaim::try_new(&state, id).ok_or_else(|| {
        Problem::conflict(
            "not_import_failed",
            "The download import is already in progress",
        )
    })?;

    let Some((before, after)) =
        db::downloads::claim_import_retry_for_movie(&state.db, id, movie.model.id, profile_id)
            .await
            .map_err(failed)?
    else {
        return Err(Problem::conflict(
            "not_import_failed",
            "The download is no longer waiting to be imported",
        ));
    };
    let event = Event::new("queue.matched")
        .target("download", id)
        .data(json!({
            "releaseTitle": download.release_title,
            "fromMovieId": current_movie_id,
            "movieId": movie.model.id,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;

    finish_rerun(&state, &plan, before, after, &movie.model.title, library_id).await
}

/// Points a failed show download at a show and maps each of its files to
/// episodes, then reruns the import with the stored mapping.
async fn match_show_download(
    caller: Require<QueueManage>,
    state: AppState,
    ip: ClientIp,
    download: db::entities::downloads::Model,
    body: MatchQueueItem,
) -> Result<Json<RetryResult>, Problem> {
    if body.movie_id.is_some() {
        return Err(Problem::validation(
            "movieId",
            "must be omitted when matching a show download",
        ));
    }
    let old_show_id = download.show_id.ok_or_else(|| {
        Problem::conflict(
            "not_show_download",
            "Only a show download can be matched to a show",
        )
    })?;
    let show_id = body
        .show_id
        .ok_or_else(|| Problem::validation("showId", "is required to match a show download"))?;
    let files = body
        .files
        .ok_or_else(|| Problem::validation("files", "is required to match a show download"))?;
    let old_show = db::shows::find(&state.db, old_show_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::QueueManage,
        old_show.root_folder_id,
    )
    .await?;
    let show = db::shows::find(&state.db, show_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::QueueManage,
        show.root_folder_id,
    )
    .await?;
    let profiles = db::shows::profiles_of(&state.db, show_id)
        .await
        .map_err(failed)?;
    let profile_id = match body.profile_id {
        Some(id) => profiles
            .iter()
            .find(|profile| profile.id == id)
            .map(|profile| profile.id)
            .ok_or_else(|| Problem::validation("profileId", "must be a profile of this show"))?,
        None => profiles
            .iter()
            .find(|profile| profile.is_primary)
            .or_else(|| profiles.first())
            .map(|profile| profile.id)
            .ok_or_else(|| Problem::conflict("no_profile", "The show has no quality profile"))?,
    };
    let mappings = crate::manual_import::validate_queue_files(&state, &download, &files).await?;
    let mut episode_ids = Vec::new();
    for mapping in &mappings {
        for id in &mapping.episode_ids {
            if !episode_ids.contains(id) {
                episode_ids.push(*id);
            }
        }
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
    crate::manual_import::queue_quality_check(
        &state,
        show_id,
        profile_id,
        &episode_ids,
        download.quality_id,
        &download.release_title,
    )
    .await?;
    let mapping = crate::importer::tv_mapping_plan(&mappings).map_err(|error| {
        tracing::error!(%error, "queue show match: could not build the file mapping");
        Problem::internal()
    })?;
    let plan = crate::importer::Plan::load(&state).await.map_err(failed)?;
    let _claim = crate::importer::ImportClaim::try_new(&state, download.id).ok_or_else(|| {
        Problem::conflict(
            "not_import_failed",
            "The download import is already in progress",
        )
    })?;
    let Some((before, after)) = db::downloads::claim_import_retry_for_show(
        &state.db,
        download.id,
        show.id,
        profile_id,
        &episode_ids,
        Some(mapping),
    )
    .await
    .map_err(failed)?
    else {
        return Err(Problem::conflict(
            "not_import_failed",
            "The download is no longer waiting to be imported",
        ));
    };
    let event = Event::new("queue.matched")
        .target("download", download.id)
        .data(json!({
            "releaseTitle": download.release_title,
            "fromShowId": old_show_id,
            "showId": show.id,
            "fileCount": files.len(),
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    finish_rerun(&state, &plan, before, after, &show.title, library_id).await
}

#[cfg(test)]
mod tests {
    use super::{
        map_qb_state, map_sab_state, qb_post_processing, remove_download, sab_post_processing,
    };

    #[test]
    fn qbittorrent_move_and_check_states_are_post_processing() {
        for state in ["moving", "checkingUP", "checkingDL", "checkingResumeData"] {
            assert_eq!(map_qb_state(state), Some("downloading"), "{state}");
            assert!(qb_post_processing(state), "{state}");
        }
        for state in ["downloading", "uploading", "pausedDL", "stalledUP"] {
            assert!(!qb_post_processing(state), "{state}");
        }
        assert_eq!(map_qb_state("uploading"), Some("completed"));
        assert_eq!(map_qb_state("checkingUP"), Some("downloading"));
    }

    #[test]
    fn every_sab_post_processing_status_stays_downloading() {
        // docs/06-state-machines.md names Repairing, Extracting, Verifying,
        // Unpacking and Moving. The rest are the same phase in SABnzbd.
        for status in [
            "Repairing",
            "Extracting",
            "Verifying",
            "Unpacking",
            "Moving",
            "QuickCheck",
            "Running",
            "Postprocessing",
        ] {
            assert_eq!(map_sab_state(status), Some("downloading"), "{status}");
            assert!(sab_post_processing(status), "{status}");
        }
        for status in ["Downloading", "Fetching", "Grabbing"] {
            assert_eq!(map_sab_state(status), Some("downloading"), "{status}");
            assert!(!sab_post_processing(status), "{status}");
        }
        assert_eq!(map_sab_state("Paused"), Some("paused"));
        assert_eq!(map_sab_state("Queued"), Some("queued"));
        assert_eq!(map_sab_state("Completed"), None);
        assert!(!sab_post_processing("Completed"));
        assert!(!sab_post_processing(""));
    }

    #[tokio::test]
    async fn remove_refuses_while_an_import_is_in_progress() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = crate::AppState::new(db, "test secret", None).await.unwrap();
        let _held = crate::importer::ImportClaim::try_new(&state, 7).unwrap();
        let problem = remove_download(&state, 7, false, false, false)
            .await
            .unwrap_err();
        assert_eq!(problem.status, 409);
        assert_eq!(problem.code, "import_in_progress");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remove_holds_the_client_lock_until_mark_removed_commits() {
        use std::time::Duration;

        use db::downloads::NewDownload;
        use db::entities::{quality_profiles, root_folders};
        use db::movies::{Metadata, NewMovie};
        use sea_orm::{ActiveModelTrait, EntityTrait, Set};
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const HASH: &str = "8c212779b4abde7c6bc608063a0d008b7e40ce32";

        let (db, dir) = db::testing::temp_db().await;
        let state = crate::AppState::new(db, "test secret", None).await.unwrap();
        let folder = root_folders::ActiveModel {
            path: Set("/movies".into()),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .one(&state.db)
            .await
            .unwrap()
            .unwrap();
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
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=abc; path=/")
                    .set_body_string("Ok."),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "hash": HASH,
                "name": "The.Matrix.1999.1080p.BluRay",
                "category": "radarr",
                "state": "downloading",
                "progress": 0.5,
                "size": 10_000_000_000_i64,
                "amount_left": 5_000_000_000_i64,
                "dlspeed": 1_000_000,
                "eta": 120,
            }])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let client = db::download_clients::create(
            &state.db,
            db::download_clients::Values {
                name: "qBit".into(),
                kind: "qbittorrent".into(),
                url: server.uri(),
                username: Some("admin".into()),
                password: None,
                api_key: None,
                category: "radarr".into(),
                remote_path: None,
                local_path: None,
                enabled: true,
                remove_completed: false,
                priority: 25,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap();
        let download = db::downloads::create(
            &state.db,
            NewDownload {
                movie_id: movie.model.id,
                movie_profile_id: Some(profile.id),
                indexer_id: None,
                download_client_id: Some(client.model.id),
                client_download_id: HASH.into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();

        let blocker = db::connect(dir.path()).await.unwrap();
        let write_lock = db::begin_immediate(&blocker).await.unwrap();
        let runner = state.clone();
        let id = download.id;
        let task =
            tokio::spawn(async move { remove_download(&runner, id, true, false, false).await });

        let mut deleted = false;
        for _ in 0..200 {
            if server.received_requests().await.is_some_and(|requests| {
                requests
                    .iter()
                    .any(|request| request.url.path() == "/api/v2/torrents/delete")
            }) {
                deleted = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(deleted, "the client delete did not run");

        let lock_key = crate::grab::client_lock_key(client.model.id);
        let guard = state.grabs.acquire(&lock_key);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), guard)
                .await
                .is_err(),
            "the client lock was released before the row was removed"
        );

        write_lock.rollback().await.unwrap();
        let removed = task.await.unwrap().unwrap();
        assert_eq!(removed.previous.state, "downloading");
        assert!(removed.removed_from_client);
        assert_eq!(
            db::downloads::find(&state.db, download.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "removed"
        );
        let _guard = state.grabs.acquire(&lock_key).await;
        server.verify().await;
        let _ = blocker.close().await;
    }
}
