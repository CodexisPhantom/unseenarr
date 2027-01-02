//! Download polling (docs/06-state-machines.md, "Download" and "Retries").
//!
//! Reconciles the active downloads with their clients: on startup once, then
//! in a loop while downloads are active. The client is the source of truth
//! only before an import starts; the state machine in
//! [`unseenarr_core::download`] decides every move.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use better_auth::seaorm::sea_orm::DbErr;
use db::entities::download_clients;
use unseenarr_core::download::{
    ClientHealth, DownloadState, Observation, PollSettings, Tracking, poll,
};
use unseenarr_core::qbittorrent::Torrent;
use unseenarr_core::seed_obligation::SeedObligation;

use crate::AppState;
use crate::download_clients::{ConnectedClient, connect};
use crate::error::Problem;
use crate::queue::{qb_post_processing, sab_post_processing, status_from_sab, status_from_torrent};

/// Database setting for the stall limit, in minutes.
pub(crate) const STALLED_KEY: &str = "downloads.stalled_timeout_minutes";
/// Default stall limit, in minutes (docs/06-state-machines.md).
pub(crate) const DEFAULT_STALLED_MINUTES: i64 = 360;
/// Largest stall limit whose seconds fit in an `i64`.
pub(crate) const MAX_STALLED_MINUTES: i64 = i64::MAX / 60;
/// Setting for the compat refresh floor and live queue cache TTL, in seconds.
pub const COMPAT_REFRESH_INTERVAL_KEY: &str = "compat.refresh_interval_seconds";
/// Default floor/TTL for compat download client polls, in seconds.
pub(crate) const DEFAULT_COMPAT_REFRESH_INTERVAL_SECONDS: i64 = 5;
/// Largest accepted compat refresh interval, in seconds.
pub(crate) const MAX_COMPAT_REFRESH_INTERVAL_SECONDS: i64 = 86_400;

/// The 409 detail for an operation refused while a movie, show, profile or
/// download client has downloads outside the final states. It names each
/// release and its state.
pub(crate) fn active_downloads_detail(
    media: &str,
    downloads: &[db::entities::downloads::Model],
) -> String {
    let listed = downloads
        .iter()
        .map(|download| format!("{} ({})", download.release_title, download.state))
        .collect::<Vec<_>>()
        .join(", ");
    format!("The {media} has active downloads. Remove or finish them in the queue first: {listed}.")
}

/// The 409 problem for an operation refused while a movie, show, profile or
/// download client has downloads outside the final states. The detail names
/// each release and its state.
pub(crate) fn active_downloads_problem(
    media: &str,
    downloads: &[db::entities::downloads::Model],
) -> Problem {
    let title = format!("The {media} has active downloads");
    let mut problem = Problem::conflict("active_downloads", &title);
    problem.detail = Some(active_downloads_detail(media, downloads));
    problem
}

/// The minimum interval between compat-triggered download client polls and
/// the lifetime of a cached live status for the compat queue reads. Zero turns
/// both bounds off.
pub(crate) async fn compat_refresh_interval(state: &AppState) -> Duration {
    let seconds = crate::bounded_i64_setting(
        state,
        COMPAT_REFRESH_INTERVAL_KEY,
        0,
        MAX_COMPAT_REFRESH_INTERVAL_SECONDS,
        DEFAULT_COMPAT_REFRESH_INTERVAL_SECONDS,
    )
    .await;
    Duration::from_secs(seconds as u64)
}

/// Serializes compat `RefreshMonitoredDownloads` polls to at most one per
/// refresh interval. The response is still the queued command.
#[derive(Clone, Default)]
pub struct CompatRefreshGate {
    last: Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
}

impl CompatRefreshGate {
    /// True when a poll may run now; marks the time in that case.
    pub async fn allow(&self, interval: Duration) -> bool {
        if interval.is_zero() {
            return true;
        }
        let mut last = self.last.lock().await;
        if last.is_some_and(|at| at.elapsed() < interval) {
            return false;
        }
        *last = Some(std::time::Instant::now());
        true
    }
}

/// Polls the active downloads against their clients. The tracking lives in
/// the database, so a new poller continues after a restart.
#[derive(Default)]
pub struct Poller;

impl Poller {
    /// A poller that has not seen any download yet.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Polls each enabled client once. `fail_after_missing_polls` is 1 at
    /// startup and 2 in the loop.
    pub async fn poll(
        &mut self,
        state: &AppState,
        now: i64,
        fail_after_missing_polls: u32,
    ) -> Result<Summary, DbErr> {
        let settings = PollSettings {
            stalled_after_seconds: stalled_timeout_seconds(state).await,
            fail_after_missing_polls: fail_after_missing_polls.max(1),
        };
        let rows = db::downloads::list_active(&state.db).await?;
        let mut kept: Vec<(db::downloads::QueuedDownload, DownloadState)> = Vec::new();
        for row in rows {
            if let Some(current) = DownloadState::parse(&row.download.state)
                && (current.is_polled()
                    || (current == DownloadState::Completed && row.download.content_path.is_none()))
            {
                kept.push((row, current));
            }
        }
        let active = !kept.is_empty();
        // One query per poll maps each movie folder to its library for event
        // scoping.
        let folder_library: HashMap<i32, i32> = db::root_folders::list(&state.db)
            .await?
            .into_iter()
            .map(|folder| (folder.id, folder.library_id))
            .collect();

        let mut by_client: HashMap<i32, (download_clients::Model, Vec<(usize, String)>)> =
            HashMap::new();
        for (index, (row, _)) in kept.iter().enumerate() {
            let Some(client_id) = row.download.download_client_id else {
                continue;
            };
            let Some(client) = row.client.clone() else {
                continue;
            };
            if !client.enabled {
                continue;
            }
            let key =
                db::downloads::client_item_key(&client.kind, &row.download.client_download_id);
            by_client
                .entry(client_id)
                .or_insert_with(|| (client, Vec::new()))
                .1
                .push((index, key));
        }

        let mut changed = 0;
        let mut failed = 0;
        for (client, items) in by_client.values() {
            let keys: HashSet<String> = items.iter().map(|(_, key)| key.clone()).collect();
            let observed = observe(state, client, &keys).await;
            let previous_health =
                ClientHealth::from_polls(u32::try_from(client.unreachable_polls).unwrap_or(0));
            let health = previous_health.after_poll(observed.is_some());
            let unreachable_polls = i32::try_from(health.unreachable_polls).unwrap_or(i32::MAX);
            if unreachable_polls != client.unreachable_polls {
                db::download_clients::set_unreachable_polls(
                    &state.db,
                    client.id,
                    unreachable_polls,
                )
                .await?;
                if health.is_unhealthy() && !previous_health.is_unhealthy() {
                    tracing::warn!(
                        client_id = client.id,
                        client = %client.name,
                        "download client marked unhealthy after three unreachable polls"
                    );
                }
            }
            for (index, key) in items {
                let (row, current) = &kept[*index];
                let (observation, content_path): (Observation, Option<String>) = match &observed {
                    None => (Observation::Unreachable, None),
                    Some(map) => match map.get(key) {
                        Some(observed) => (observed.observation.clone(), observed.path.clone()),
                        None => (Observation::Missing, None),
                    },
                };
                if let Some(path) = content_path.as_deref().map(str::trim)
                    && !path.is_empty()
                    && row.download.content_path.as_deref() != Some(path)
                {
                    db::downloads::set_content_path(&state.db, row.download.id, path).await?;
                }
                if *current == DownloadState::Completed {
                    continue;
                }
                let seen_progress = match &observation {
                    Observation::Present { progress, .. } => *progress,
                    Observation::Missing | Observation::Unreachable => 0.0,
                };
                let tracking = match row.download.last_progress_at {
                    Some(last_progress_at) => Tracking {
                        progress: row.download.tracked_progress,
                        last_progress_at,
                        missing_polls: u32::try_from(row.download.missing_polls.max(0))
                            .unwrap_or(0),
                    },
                    None => Tracking::new(seen_progress, now),
                };
                let decision = poll(*current, &tracking, &observation, settings, now);
                let stored_missing =
                    i32::try_from(decision.tracking.missing_polls).unwrap_or(i32::MAX);
                if row.download.last_progress_at != Some(decision.tracking.last_progress_at)
                    || row.download.tracked_progress != decision.tracking.progress
                    || row.download.missing_polls != stored_missing
                {
                    db::downloads::set_tracking(&state.db, row.download.id, &decision.tracking)
                        .await?;
                }
                let library = folder_library.get(&row.root_folder_id).copied();
                if decision.state != *current {
                    let reason = decision
                        .error
                        .clone()
                        .unwrap_or_else(|| "download failed".to_owned());
                    let moved = if decision.state == DownloadState::Failed {
                        db::downloads::fail_and_blocklist(
                            &state.db,
                            row.download.id,
                            decision.error.clone(),
                            &reason,
                        )
                        .await?
                    } else {
                        db::downloads::advance(
                            &state.db,
                            row.download.id,
                            decision.state,
                            decision.error.clone(),
                        )
                        .await?
                    };
                    let Some((before, after)) = moved else {
                        continue;
                    };
                    changed += 1;
                    if decision.state == DownloadState::Completed {
                        let completed_payload = match (row.movie_id, row.show_id) {
                            (Some(movie_id), _) => serde_json::json!({
                                "movieId": movie_id,
                                "movieTitle": row.title,
                                "downloadId": row.download.id,
                                "releaseTitle": after.release_title,
                                "contentPath": after.content_path,
                            }),
                            (None, Some(show_id)) => serde_json::json!({
                                "showId": show_id,
                                "showTitle": row.title,
                                "episodeIds": row.episode_ids,
                                "downloadId": row.download.id,
                                "releaseTitle": after.release_title,
                                "contentPath": after.content_path,
                            }),
                            (None, None) => serde_json::json!({
                                "downloadId": row.download.id,
                                "releaseTitle": after.release_title,
                                "contentPath": after.content_path,
                            }),
                        };
                        crate::events::emit(
                            state,
                            "download.completed",
                            completed_payload,
                            crate::events::SYSTEM_ACTOR,
                            Some(&format!("download:{}", row.download.id)),
                        )
                        .await;
                    }
                    if decision.state == DownloadState::Failed {
                        failed += 1;
                        if let (Some(client), Observation::Present { .. }) =
                            (row.client.as_ref(), &observation)
                        {
                            remove_failed_from_client(
                                state,
                                client,
                                row.download.id,
                                &row.download.client_download_id,
                            )
                            .await;
                        }
                        let failed_payload = match (row.movie_id, row.show_id) {
                            (Some(movie_id), _) => serde_json::json!({
                                "movieId": movie_id,
                                "movieTitle": row.title,
                                "downloadId": row.download.id,
                                "releaseTitle": after.release_title,
                                "message": decision.error.clone().unwrap_or_default(),
                            }),
                            (None, Some(show_id)) => serde_json::json!({
                                "showId": show_id,
                                "showTitle": row.title,
                                "episodeIds": row.episode_ids,
                                "downloadId": row.download.id,
                                "releaseTitle": after.release_title,
                                "message": decision.error.clone().unwrap_or_default(),
                            }),
                            (None, None) => serde_json::json!({
                                "downloadId": row.download.id,
                                "releaseTitle": after.release_title,
                                "message": decision.error.clone().unwrap_or_default(),
                            }),
                        };
                        // The history trail keeps the failure (and the
                        // blocklisting it caused) after the queue row is
                        // gone. A missing row must not fail the poll.
                        let recorded = match row.movie_id {
                            Some(movie_id) => {
                                db::history::record_failed(
                                    &state.db,
                                    movie_id,
                                    failed_payload.to_string(),
                                )
                                .await
                            }
                            None => {
                                db::history::record_failed_show(
                                    &state.db,
                                    row.show_id,
                                    row.episode_ids.first().copied(),
                                    failed_payload.to_string(),
                                )
                                .await
                            }
                        };
                        if let Err(error) = recorded {
                            tracing::warn!(
                                download_id = row.download.id,
                                %error,
                                "could not record the failed download in history"
                            );
                        }
                        if let Some(movie_id) = row.movie_id
                            && let Err(error) = db::history::record_blocklisted(
                                &state.db,
                                movie_id,
                                failed_payload.to_string(),
                            )
                            .await
                        {
                            tracing::warn!(
                                download_id = row.download.id,
                                %error,
                                "could not record the blocklisted release in history"
                            );
                        } else if row.movie_id.is_none()
                            && row.show_id.is_some()
                            && let Err(error) = db::history::record_blocklisted_show(
                                &state.db,
                                row.show_id,
                                row.episode_ids.first().copied(),
                                failed_payload.to_string(),
                            )
                            .await
                        {
                            tracing::warn!(
                                download_id = row.download.id,
                                %error,
                                "could not record the blocklisted release in history"
                            );
                        }
                        crate::events::emit(
                            state,
                            "download.failed",
                            failed_payload,
                            crate::events::SYSTEM_ACTOR,
                            Some(&format!("download:{}", row.download.id)),
                        )
                        .await;
                        // The failed release is blocklisted, so look for another.
                        let automation_paused = crate::automation::paused(state).await;
                        if automation_paused {
                            tracing::info!(
                                download_id = row.download.id,
                                "re-search after failed download skipped because automation is paused"
                            );
                        }
                        if !automation_paused && let Some(movie_id) = row.movie_id {
                            match db::movies::find(&state.db, movie_id).await {
                                Ok(Some(movie)) => {
                                    if let Err(problem) = crate::missing_search::search_movie(
                                        state,
                                        &movie,
                                        crate::events::SYSTEM_ACTOR,
                                    )
                                    .await
                                    {
                                        tracing::warn!(
                                            movie_id = movie.model.id,
                                            download_id = row.download.id,
                                            detail = %problem.title,
                                            "re-search after failed download failed"
                                        );
                                    }
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    tracing::warn!(
                                        download_id = row.download.id,
                                        %error,
                                        "movie lookup after failed download failed"
                                    );
                                }
                            }
                        } else if !automation_paused
                            && row.show_id.is_some()
                            && let Err(error) = crate::missing_search::search_tv_episodes(
                                state,
                                &row.episode_ids,
                                row.download.show_profile_id,
                                crate::events::SYSTEM_ACTOR,
                            )
                            .await
                        {
                            tracing::warn!(
                                download_id = row.download.id,
                                %error,
                                "re-search after failed show download failed"
                            );
                        }
                    }
                    match library {
                        Some(library_id) => {
                            state.publish_download_state_changed_in_library(
                                row.download.id,
                                &before.state,
                                &after.state,
                                library_id,
                            );
                            state.publish_download_progress_update_in_library(
                                row.download.id,
                                decision.progress,
                                decision.speed,
                                decision.eta,
                                &after.state,
                                library_id,
                            );
                        }
                        None => {
                            state.publish_download_state_changed(
                                row.download.id,
                                &before.state,
                                &after.state,
                            );
                            state.publish_download_progress_update(
                                row.download.id,
                                decision.progress,
                                decision.speed,
                                decision.eta,
                                &after.state,
                            );
                        }
                    }
                } else if matches!(observation, Observation::Present { .. }) {
                    match library {
                        Some(library_id) => {
                            state.publish_download_progress_update_in_library(
                                row.download.id,
                                decision.progress,
                                decision.speed,
                                decision.eta,
                                &row.download.state,
                                library_id,
                            );
                        }
                        None => {
                            state.publish_download_progress_update(
                                row.download.id,
                                decision.progress,
                                decision.speed,
                                decision.eta,
                                &row.download.state,
                            );
                        }
                    }
                }
            }
        }

        remove_completed(state).await;
        crate::cross_seed::trigger_poll(state);
        Ok(Summary {
            active,
            changed,
            failed,
        })
    }
}

/// What one [`Poller::poll`] did.
pub struct Summary {
    pub active: bool,
    pub changed: usize,
    pub failed: usize,
}

/// Deletes `key` with its data from `client`. Errors are text so the poller
/// can log them without failing the poll.
async fn delete_from_client(
    state: &AppState,
    client: &download_clients::Model,
    key: &str,
) -> Result<(), String> {
    let connected = connect(state, client).map_err(|problem| problem.title.clone())?;
    match connected {
        ConnectedClient::Qbittorrent(qb) => {
            qb.delete_keeping_shared_files(&client.category, &[key.to_owned()], |_| true)
                .await
                .map_err(|error| error.to_string())?;
        }
        ConnectedClient::Sabnzbd(sab) => {
            sab.delete(&client.category, &[key.to_owned()], true)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// The seeding obligations of the rows that reference one client item. An
/// unreadable stored obligation fails closed.
#[derive(Default)]
struct ClientObligations {
    obligations: Vec<SeedObligation>,
    unreadable: bool,
}

impl ClientObligations {
    fn is_met_by(&self, torrent: &Torrent) -> bool {
        !self.unreadable
            && self
                .obligations
                .iter()
                .all(|obligation| obligation.is_met_by(torrent))
    }
}

/// Adds one row's stored obligation to `obligations`, logging a row whose
/// non-null obligation cannot be decoded.
fn record_obligation(
    obligations: &mut HashMap<String, ClientObligations>,
    key: &str,
    row: &db::entities::downloads::Model,
) {
    match db::downloads::stored_seed_obligation(row) {
        db::downloads::StoredSeedObligation::None => {}
        db::downloads::StoredSeedObligation::Present(obligation) => {
            obligations
                .entry(key.to_owned())
                .or_default()
                .obligations
                .push(obligation);
        }
        db::downloads::StoredSeedObligation::Unreadable(error) => {
            tracing::error!(
                download_id = row.id,
                %error,
                "stored seeding obligation cannot be decoded; treating it as open"
            );
            obligations.entry(key.to_owned()).or_default().unreadable = true;
        }
    }
}

/// Removes a failed download's client item with its data unless another row
/// still shares the item: an imported row keeps seeding its data, and an
/// active row belongs to a later grab. A lookup error also leaves the item in
/// the client. A stored seeding obligation (including an unreadable one) also
/// leaves the item in the client, because this path cannot prove it is met.
/// Runs under the per-client lock used by grabs.
async fn remove_failed_from_client(
    state: &AppState,
    client: &download_clients::Model,
    download_id: i32,
    client_download_id: &str,
) {
    let _guard = state
        .grabs
        .acquire(&crate::grab::client_lock_key(client.id))
        .await;
    let rows = match db::downloads::list_for_client_item(&state.db, client.id, client_download_id)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                download_id,
                client_id = client.id,
                %error,
                "could not check whether the failed download shares its client item; leaving it in the client"
            );
            return;
        }
    };
    if db::downloads::client_item_shared(&rows, download_id) {
        tracing::warn!(
            download_id,
            client_id = client.id,
            client_download_id,
            "the failed download's client item is shared; leaving it in the client"
        );
        return;
    }
    if rows.iter().any(|row| {
        let stored = db::downloads::stored_seed_obligation(row);
        if let db::downloads::StoredSeedObligation::Unreadable(ref error) = stored {
            tracing::error!(
                download_id = row.id,
                %error,
                "stored seeding obligation cannot be decoded; leaving the failed torrent in the client"
            );
        }
        !matches!(stored, db::downloads::StoredSeedObligation::None)
    }) {
        tracing::warn!(
            download_id,
            client_id = client.id,
            client_download_id,
            "the failed download has a seeding obligation; leaving it in the client"
        );
        return;
    }
    if let Err(error) = delete_from_client(state, client, client_download_id).await {
        tracing::warn!(
            download_id,
            %error,
            "failed download was blocklisted but not removed from the client"
        );
    }
}

/// Deletes imported torrents whose seeding limits are reached, for clients
/// with `remove_completed` on, and sends the seeding alerts of torrents with
/// an open obligation that stopped or disappeared (issue #739). Both use one
/// live listing per client. Never fails the poll; every client error is
/// logged and skipped.
async fn remove_completed(state: &AppState) {
    let clients = match db::download_clients::list(&state.db).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "remove completed sweep failed to list clients");
            return;
        }
    };
    let qb_clients: Vec<download_clients::Model> = clients
        .into_iter()
        .map(|client| client.model)
        .filter(|client| client.enabled && client.kind == "qbittorrent")
        .collect();
    let client_ids: Vec<i32> = qb_clients.iter().map(|client| client.id).collect();
    let seeding_rows = match db::downloads::list_seeding_for_clients(&state.db, &client_ids).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "seeding sweep failed to list downloads");
            return;
        }
    };
    let eligible: Vec<i32> = qb_clients
        .iter()
        .filter(|client| client.remove_completed)
        .map(|client| client.id)
        .collect();
    let imported = match db::downloads::list_imported_for_clients(&state.db, &eligible).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "remove completed sweep failed to list imports");
            return;
        }
    };
    struct ClientSweep {
        client: download_clients::Model,
        keys: HashSet<String>,
        obligations: HashMap<String, ClientObligations>,
    }
    let mut by_client: HashMap<i32, ClientSweep> = HashMap::new();
    for row in imported {
        let Some(client) = row.client else { continue };
        let key = db::downloads::client_item_key(&client.kind, &row.download.client_download_id);
        let sweep = by_client.entry(client.id).or_insert_with(|| ClientSweep {
            client,
            keys: HashSet::new(),
            obligations: HashMap::new(),
        });
        sweep.keys.insert(key.clone());
        record_obligation(&mut sweep.obligations, &key, &row.download);
    }
    let mut needed: HashSet<i32> = by_client.keys().copied().collect();
    for row in &seeding_rows {
        needed.insert(row.client.id);
    }
    let client_models: HashMap<i32, download_clients::Model> = qb_clients
        .iter()
        .map(|client| (client.id, client.clone()))
        .collect();
    let mut torrents_by_client: HashMap<i32, Option<HashMap<String, Torrent>>> = HashMap::new();
    for client_id in needed {
        let Some(client) = client_models.get(&client_id) else {
            continue;
        };
        let torrents = crate::seeding::fetch_torrents(state, client).await;
        torrents_by_client.insert(client_id, torrents);
    }
    let failed_met = crate::seeding::check_alerts(state, seeding_rows, &torrents_by_client).await;
    for sweep in by_client.values() {
        let client = &sweep.client;
        let Some(Some(by_hash)) = torrents_by_client.get(&client.id) else {
            continue;
        };
        let mut finished: Vec<String> = sweep
            .keys
            .iter()
            .filter(|hash| {
                by_hash.get(*hash).is_some_and(|torrent| {
                    torrent.seeding_finished()
                        && sweep
                            .obligations
                            .get(*hash)
                            .is_none_or(|obligations| obligations.is_met_by(torrent))
                })
            })
            .cloned()
            .collect();
        finished.sort();
        finished.dedup();
        finished.retain(|hash| !failed_met.contains(&(client.id, hash.clone())));
        if finished.is_empty() {
            continue;
        }
        let Some(_guard) = state
            .grabs
            .try_acquire(&crate::grab::client_lock_key(client.id))
        else {
            tracing::debug!(
                client_id = client.id,
                "remove completed sweep skipped while a grab holds the client lock"
            );
            continue;
        };
        // Re-read every row sharing a finished item under the lock so an
        // import that completed during the listing cannot hide its obligation
        // or an active row.
        let rows = match db::downloads::list_for_client_items(&state.db, client.id, &finished).await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    client_id = client.id,
                    %error,
                    "remove completed sweep cannot re-check downloads"
                );
                continue;
            }
        };
        let mut active_hashes: HashSet<String> = HashSet::new();
        let mut obligations: HashMap<String, ClientObligations> = HashMap::new();
        for row in &rows {
            let key = db::downloads::client_item_key(&client.kind, &row.client_download_id);
            if !db::downloads::is_final_state(&row.state) {
                active_hashes.insert(key.clone());
            }
            record_obligation(&mut obligations, &key, row);
        }
        finished.retain(|hash| !active_hashes.contains(hash));
        if finished.is_empty() {
            continue;
        }
        let loaded_seeding_ids: Vec<i32> = rows
            .iter()
            .filter(|row| row.seed_obligation.is_some())
            .filter(|row| {
                let key = db::downloads::client_item_key(&client.kind, &row.client_download_id);
                finished.contains(&key)
            })
            .map(|row| row.id)
            .collect();
        if !loaded_seeding_ids.is_empty()
            && let Err(error) =
                db::downloads::mark_seeding_met(&state.db, &loaded_seeding_ids).await
        {
            tracing::warn!(
                client_id = client.id,
                %error,
                "remove completed sweep cannot mark the loaded seeding rows met; skipping the delete"
            );
            continue;
        }
        let keep = |torrent: &Torrent| {
            let key = db::downloads::client_item_key(&client.kind, &torrent.hash);
            torrent.seeding_finished()
                && obligations
                    .get(&key)
                    .is_none_or(|obligations| obligations.is_met_by(torrent))
        };
        let connected = match connect(state, client) {
            Ok(connected) => connected,
            Err(problem) => {
                tracing::warn!(
                    client_id = client.id,
                    detail = %problem.title,
                    "remove completed sweep cannot reach the client"
                );
                continue;
            }
        };
        let ConnectedClient::Qbittorrent(qb) = connected else {
            continue;
        };
        match qb
            .delete_keeping_shared_files(&client.category, &finished, keep)
            .await
        {
            Ok(deleted) => {
                if !deleted.is_empty() {
                    tracing::info!(
                        client_id = client.id,
                        removed = deleted.len(),
                        "removed completed torrents from the client"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(client_id = client.id, %error, "remove completed sweep cannot delete the torrents");
            }
        }
    }
}

/// Stores the path the client currently reports for one download row. The
/// stored path is kept when the client has no path or cannot be reached.
pub(crate) async fn refresh_content_path(
    state: &AppState,
    download: &db::entities::downloads::Model,
) {
    let Some(client_id) = download.download_client_id else {
        return;
    };
    let client = match db::download_clients::find(&state.db, client_id).await {
        Ok(Some(client)) if client.model.enabled => client.model,
        Ok(_) => return,
        Err(error) => {
            tracing::warn!(
                download = download.id,
                %error,
                "could not read the download client to refresh the content path"
            );
            return;
        }
    };
    let key = db::downloads::client_item_key(&client.kind, &download.client_download_id);
    let Some(observed) = observe(state, &client, &HashSet::from([key.clone()])).await else {
        return;
    };
    let Some(path) = observed
        .get(&key)
        .and_then(|observed| observed.path.as_deref())
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        return;
    };
    if download.content_path.as_deref() == Some(path) {
        return;
    }
    if let Err(error) = db::downloads::set_content_path(&state.db, download.id, path).await {
        tracing::warn!(
            download = download.id,
            %error,
            "could not refresh the content path"
        );
    }
}

/// What one client answer says about one download: the state machine's
/// observation and, when the client names it, the release's path.
struct Observed {
    observation: Observation,
    path: Option<String>,
}

/// One fetch of what `client` says about the wanted `keys`. `None` means the
/// client did not answer; a `Some` map without a key means the item is
/// missing from the client.
async fn observe(
    state: &AppState,
    client: &download_clients::Model,
    keys: &HashSet<String>,
) -> Option<HashMap<String, Observed>> {
    let connected = match connect(state, client) {
        Ok(connected) => connected,
        Err(_) => return None,
    };
    match connected {
        ConnectedClient::Qbittorrent(qb) => match qb.torrents(&client.category).await {
            Err(_) => None,
            Ok(torrents) => Some(
                torrents
                    .into_iter()
                    .map(|torrent| {
                        let live = status_from_torrent(&torrent);
                        let observation = match live.state {
                            Some("paused") => Observation::Present {
                                progress: live.progress,
                                queued: false,
                                paused: true,
                                complete: false,
                                post_processing: false,
                                speed: 0,
                                eta: live.eta,
                                error: None,
                            },
                            Some("completed") => Observation::Present {
                                progress: 1.0,
                                queued: false,
                                paused: false,
                                complete: true,
                                post_processing: false,
                                speed: 0,
                                eta: None,
                                error: None,
                            },
                            Some("queued") => Observation::Present {
                                progress: live.progress,
                                queued: true,
                                paused: false,
                                complete: false,
                                post_processing: false,
                                speed: 0,
                                eta: live.eta,
                                error: None,
                            },
                            Some("downloading") => Observation::Present {
                                progress: live.progress,
                                queued: false,
                                paused: false,
                                complete: false,
                                post_processing: qb_post_processing(&torrent.state),
                                speed: live.speed,
                                eta: live.eta,
                                error: None,
                            },
                            _ => Observation::Present {
                                progress: live.progress,
                                queued: false,
                                paused: false,
                                complete: false,
                                post_processing: false,
                                speed: live.speed,
                                eta: live.eta,
                                error: matches!(torrent.state.as_str(), "error" | "missingFiles")
                                    .then(|| {
                                        format!(
                                            "qBittorrent reports the torrent in state {}",
                                            torrent.state
                                        )
                                    }),
                            },
                        };
                        (
                            db::downloads::client_item_key(&client.kind, &torrent.hash),
                            Observed {
                                observation,
                                path: Some(torrent.content_path).filter(|path| !path.is_empty()),
                            },
                        )
                    })
                    .collect(),
            ),
        },
        ConnectedClient::Sabnzbd(sab) => {
            let slots = match sab.queue(&client.category).await {
                Err(_) => return None,
                Ok(slots) => slots,
            };
            let mut map: HashMap<String, Observed> = slots
                .into_iter()
                .map(|slot| {
                    let live = status_from_sab(&slot);
                    let observation = match live.state {
                        Some("paused") => Observation::Present {
                            progress: live.progress,
                            queued: false,
                            paused: true,
                            complete: false,
                            post_processing: false,
                            speed: 0,
                            eta: None,
                            error: None,
                        },
                        _ => Observation::Present {
                            progress: live.progress,
                            queued: live.state == Some("queued"),
                            paused: false,
                            complete: false,
                            post_processing: sab_post_processing(&slot.status),
                            speed: 0,
                            eta: None,
                            error: None,
                        },
                    };
                    (
                        slot.nzo_id,
                        Observed {
                            observation,
                            path: None,
                        },
                    )
                })
                .collect();
            if keys.iter().any(|key| !map.contains_key(key)) {
                // A history that cannot be read is not proof the job is gone.
                let history = match sab.history(&client.category).await {
                    Ok(history) => history,
                    Err(_) => return None,
                };
                let by_id: HashMap<&str, _> = history
                    .iter()
                    .map(|item| (item.nzo_id.as_str(), item))
                    .collect();
                for key in keys {
                    if map.contains_key(key) {
                        continue;
                    }
                    let Some(item) = by_id.get(key.as_str()) else {
                        continue;
                    };
                    let observation = match item.status.as_str() {
                        "Completed" => Observation::Present {
                            progress: 1.0,
                            queued: false,
                            paused: false,
                            complete: true,
                            post_processing: false,
                            speed: 0,
                            eta: None,
                            error: None,
                        },
                        "Failed" => {
                            let reason = item.fail_message.trim();
                            Observation::Present {
                                progress: 0.0,
                                queued: false,
                                paused: false,
                                complete: false,
                                post_processing: false,
                                speed: 0,
                                eta: None,
                                error: Some(if reason.is_empty() {
                                    "SABnzbd reports the job as failed".to_owned()
                                } else {
                                    reason.to_owned()
                                }),
                            }
                        }
                        // Post-processing (repair, unpack, verify, move) is
                        // still in progress, not a vanished job.
                        _ => Observation::Present {
                            progress: 1.0,
                            queued: false,
                            paused: false,
                            complete: false,
                            post_processing: sab_post_processing(&item.status),
                            speed: 0,
                            eta: None,
                            error: None,
                        },
                    };
                    map.insert(
                        key.clone(),
                        Observed {
                            observation,
                            path: Some(item.storage.clone()).filter(|path| !path.is_empty()),
                        },
                    );
                }
            }
            Some(map)
        }
    }
}

/// Resolves the stall limit in seconds: the `UNSEENARR_SETTING_DOWNLOADS_`
/// override wins, then the settings table, then the default. Negatives clamp
/// to 0, which turns the stall check off.
async fn stalled_timeout_seconds(state: &AppState) -> i64 {
    let minutes = if let Some(raw) = state.settings_overrides.get(STALLED_KEY) {
        raw.expose()
            .trim()
            .parse::<i64>()
            .unwrap_or(DEFAULT_STALLED_MINUTES)
    } else {
        db::settings::get_i64(&state.db, STALLED_KEY)
            .await
            .ok()
            .flatten()
            .unwrap_or(DEFAULT_STALLED_MINUTES)
    };
    minutes.clamp(0, MAX_STALLED_MINUTES).saturating_mul(60)
}

/// Reconciles active downloads with their clients once, before serving.
pub async fn reconcile_on_startup(state: &AppState) {
    let mut poller = Poller::new();
    let now = chrono::Utc::now().timestamp();
    match poller.poll(state, now, 1).await {
        Ok(summary) => {
            tracing::info!(
                changed = summary.changed,
                failed = summary.failed,
                "downloads reconciled on startup"
            );
        }
        Err(error) => {
            tracing::warn!(%error, "downloads reconcile on startup failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_download_cleanup_lookup_error_leaves_the_client_item() {
        use sea_orm::ConnectionTrait as _;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        state
            .db
            .execute_unprepared("DROP TABLE downloads")
            .await
            .unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let client = download_clients::Model {
            id: 1,
            name: "qBit".into(),
            kind: "qbittorrent".into(),
            url: server.uri(),
            username: None,
            password: None,
            api_key: None,
            category: "unseenarr".into(),
            remote_path: None,
            local_path: None,
            remove_completed: false,
            priority: 25,
            enabled: true,
            unreachable_polls: 0,
            created_at: db::now(),
        };
        remove_failed_from_client(&state, &client, 1, "hash").await;
        server.verify().await;
    }

    #[tokio::test]
    async fn remove_completed_skips_a_busy_client_lock_and_runs_on_a_later_sweep() {
        use sea_orm::ConnectionTrait as _;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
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
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "hash": "aaaabbbbccccddddeeeeffff0000111122223333",
                    "name": "The.Matrix.1999.1080p.BluRay",
                    "category": "unseenarr",
                    "state": "stoppedUP",
                    "progress": 1.0,
                    "ratio": 1.5,
                    "ratio_limit": 1.0,
                    "seeding_time": 3_600,
                    "seeding_time_limit": -1,
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let sql = format!(
            "INSERT INTO root_folders (id, path, created_at) VALUES (1, '/movies', '2026-01-01T00:00:00.000Z');
             INSERT INTO movies (id, tmdb_id, title, sort_title, year, status, root_folder_id, folder_name, monitored, minimum_availability, added_at, updated_at) \
             VALUES (1, 603, 'The Matrix', 'matrix', 1999, 'released', 1, 'The Matrix (1999)', 1, 'released', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
             INSERT INTO download_clients (id, name, kind, url, username, category, remove_completed, enabled, created_at) \
             VALUES (1, 'qBit', 'qbittorrent', '{}', 'admin', 'unseenarr', 1, 1, '2026-01-01T00:00:00.000Z');
             INSERT INTO downloads (id, movie_id, download_client_id, client_download_id, release_title, quality_id, size, state, grabbed_at) \
             VALUES (1, 1, 1, 'aaaabbbbccccddddeeeeffff0000111122223333', 'The.Matrix.1999.1080p.BluRay', 7, 1000, 'imported', '2026-01-01T00:00:00.000Z');",
            server.uri()
        );
        state.db.execute_unprepared(&sql).await.unwrap();
        let held = state.grabs.acquire(&crate::grab::client_lock_key(1)).await;
        tokio::time::timeout(Duration::from_millis(500), remove_completed(&state))
            .await
            .expect("the sweep skips a busy client instead of waiting");
        drop(held);
        remove_completed(&state).await;
        server.verify().await;
    }

    #[tokio::test]
    async fn compat_refresh_interval_falls_back_outside_the_range() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        assert_eq!(
            compat_refresh_interval(&state).await,
            Duration::from_secs(DEFAULT_COMPAT_REFRESH_INTERVAL_SECONDS as u64)
        );
        for (value, expected) in [(0, 0), (5, 5), (86_400, 86_400), (-1, 5), (86_401, 5)] {
            db::settings::set_i64(&state.db, COMPAT_REFRESH_INTERVAL_KEY, value)
                .await
                .unwrap();
            assert_eq!(
                compat_refresh_interval(&state).await,
                Duration::from_secs(expected),
                "{value}"
            );
        }
        let mut overridden = state.clone();
        overridden.settings_overrides = db::settings::Overrides::from_vars([(
            db::settings::Overrides::var_name(COMPAT_REFRESH_INTERVAL_KEY),
            "30".to_owned(),
        )]);
        assert_eq!(
            compat_refresh_interval(&overridden).await,
            Duration::from_secs(30)
        );
    }

    #[tokio::test]
    async fn an_oversized_stall_minutes_override_does_not_overflow_seconds() {
        let (db, _dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.settings_overrides = db::settings::Overrides::from_vars([(
            db::settings::Overrides::var_name(STALLED_KEY),
            i64::MAX.to_string(),
        )]);
        assert_eq!(
            stalled_timeout_seconds(&state).await,
            MAX_STALLED_MINUTES * 60
        );
    }
}
