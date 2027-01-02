//! Seeding page (`GET /api/v1/seeding`) and the seeding alerts raised by the
//! download sweep (issue #739, docs/05-api.md).
//!
//! Only torrents Unseenarr added are listed: each item comes from an imported
//! download row with a stored seeding obligation. Client values are read live
//! from qBittorrent; an unreachable client is reported as `unknown`, never as
//! a disappeared torrent.

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Query, State};
use db::downloads::{SeedingDownload, StoredSeedObligation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unseenarr_core::permission::Permission;
use unseenarr_core::qbittorrent::Torrent;
use unseenarr_core::seed_obligation::{SeedObligation, SeedRule};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{QueueRead, Require, allowed_root_folders};
use crate::download_clients::{ConnectedClient, connect};
use crate::error::Problem;

/// Status values of a seeding item, also accepted by the `status` filter.
const STATUSES: [&str; 4] = ["open", "met", "atRisk", "unknown"];
/// Notification event when a torrent with an open obligation stops seeding.
pub(crate) const SEEDING_STOPPED: &str = "seeding_stopped";
/// Notification event when a torrent with an open obligation disappears.
pub(crate) const SEEDING_DISAPPEARED: &str = "seeding_disappeared";

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "seeding");
    Problem::internal()
}

/// Query of `GET /api/v1/seeding`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct SeedingParams {
    /// Only items with this status: `open`, `met`, `atRisk` or `unknown`.
    status: Option<String>,
}

/// One torrent Unseenarr added that still has a seeding obligation.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SeedingItem {
    pub id: i32,
    /// Set for a movie download, `null` for a show download.
    pub movie_id: Option<i32>,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    /// Set for a show download, `null` for a movie download.
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    pub release_title: String,
    pub download_client_id: i32,
    pub download_client_name: String,
    pub indexer_id: Option<i32>,
    pub indexer_name: Option<String>,
    pub torrent_hash: String,
    /// True for a cross-seeded target torrent.
    pub cross_seed: bool,
    /// The source download row this torrent belongs to: itself for a source
    /// download, or the source of a cross-seeded target.
    pub source_download_id: Option<i32>,
    /// Source torrent hash, shared by a source download and its cross-seeded
    /// targets so the page can show related torrents together.
    pub source_hash: String,
    /// `open`, `met`, `atRisk` or `unknown`.
    pub status: String,
    /// Why the item is at risk or unknown: `paused`, `stopped`, `missing` or
    /// `unreachable`. Null otherwise.
    pub reason: Option<String>,
    /// Raw qBittorrent state, null when the torrent is missing or the client
    /// is unreachable.
    pub torrent_state: Option<String>,
    /// Client-reported upload ratio, null when unknown.
    pub ratio: Option<f64>,
    /// Client-reported seeding time in seconds, null when unknown.
    pub seeding_time_seconds: Option<i64>,
    pub minimum_ratio: Option<f64>,
    pub minimum_seed_time_seconds: Option<i64>,
    /// `either` or `both`.
    pub rule: String,
    /// Upload ratio still needed, null when unknown or no ratio minimum.
    pub remaining_ratio: Option<f64>,
    /// Seeding seconds still needed, null when unknown or no time minimum.
    pub remaining_seed_time_seconds: Option<i64>,
}

/// Imported rows that reference one client item, grouped by torrent.
#[derive(Debug, Clone)]
pub(crate) struct SeedingGroup {
    pub(crate) representative: SeedingDownload,
    pub(crate) row_ids: Vec<i32>,
    pub(crate) obligations: Vec<SeedObligation>,
    pub(crate) unreadable: bool,
    pub(crate) minimum_ratio: Option<f64>,
    pub(crate) minimum_seed_time_seconds: Option<i64>,
    pub(crate) rule: SeedRule,
    pub(crate) seen: bool,
    pub(crate) met: bool,
    pub(crate) alert: Option<String>,
    pub(crate) alert_synced: bool,
}

impl SeedingGroup {
    fn is_met_by(&self, torrent: &Torrent) -> bool {
        !self.unreadable
            && !self.obligations.is_empty()
            && self
                .obligations
                .iter()
                .all(|obligation| obligation.is_met_by(torrent))
    }
}

/// A group of rows with the same client item, in first-seen order.
pub(crate) fn group_seeding_rows(rows: Vec<SeedingDownload>) -> Vec<SeedingGroup> {
    let mut order: Vec<(i32, String, bool)> = Vec::new();
    let mut groups: HashMap<(i32, String, bool), Vec<SeedingDownload>> = HashMap::new();
    for row in rows {
        let key = (
            row.client.id,
            db::downloads::client_item_key(&row.client.kind, &row.download.client_download_id),
            row.cross_seed,
        );
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(row);
    }
    order
        .into_iter()
        .filter_map(|key| groups.remove(&key))
        .filter_map(|mut rows| {
            rows.sort_by_key(|row| row.download.id);
            let representative = rows.last()?.clone();
            let row_ids: Vec<i32> = rows.iter().map(|row| row.download.id).collect();
            let seen = rows.iter().all(|row| row.download.seeding_seen);
            let met = rows.iter().all(|row| row.download.seeding_met);
            let alert = rows
                .first()
                .and_then(|row| row.download.seeding_alert.clone());
            let alert_synced = rows.iter().all(|row| row.download.seeding_alert == alert);
            let mut obligations = Vec::new();
            let mut unreadable = false;
            let mut minimum_ratio: Option<f64> = None;
            let mut minimum_seed_time_seconds: Option<i64> = None;
            let mut rule: Option<SeedRule> = None;
            for row in &rows {
                match db::downloads::stored_seed_obligation(&row.download) {
                    StoredSeedObligation::None => {}
                    StoredSeedObligation::Present(obligation) => {
                        if let Some(ratio) = obligation.minimum_ratio {
                            minimum_ratio = Some(minimum_ratio.map_or(ratio, |min| min.max(ratio)));
                        }
                        if let Some(seconds) = obligation.minimum_seed_time_seconds {
                            minimum_seed_time_seconds = Some(
                                minimum_seed_time_seconds.map_or(seconds, |min| min.max(seconds)),
                            );
                        }
                        rule = Some(match (rule, obligation.rule) {
                            (Some(SeedRule::Both), _) | (_, SeedRule::Both) => SeedRule::Both,
                            _ => SeedRule::Either,
                        });
                        obligations.push(obligation);
                    }
                    StoredSeedObligation::Unreadable(error) => {
                        tracing::error!(
                            download_id = row.download.id,
                            %error,
                            "stored seeding obligation cannot be decoded; treating it as open"
                        );
                        unreadable = true;
                    }
                }
            }
            Some(SeedingGroup {
                representative,
                row_ids,
                obligations,
                unreadable,
                minimum_ratio,
                minimum_seed_time_seconds,
                rule: rule.unwrap_or(SeedRule::Both),
                seen,
                met,
                alert,
                alert_synced,
            })
        })
        .collect()
}

/// What the client says about one grouped torrent and what that means for
/// its obligation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Evaluation {
    pub(crate) status: &'static str,
    pub(crate) reason: Option<&'static str>,
    /// True when the obligation was already met and the torrent is gone from
    /// the client, so the item is neither listed nor alerted.
    pub(crate) closed: bool,
    pub(crate) torrent_state: Option<String>,
    pub(crate) ratio: Option<f64>,
    pub(crate) seeding_time_seconds: Option<i64>,
    pub(crate) remaining_ratio: Option<f64>,
    pub(crate) remaining_seed_time_seconds: Option<i64>,
    pub(crate) alert_event: Option<&'static str>,
}

fn risk_reason(torrent: &Torrent) -> Option<&'static str> {
    match torrent.state.as_str() {
        "error" | "missingFiles" => Some("stopped"),
        state if state.starts_with("paused") => Some("paused"),
        state if state.starts_with("stopped") => Some("stopped"),
        _ => None,
    }
}

fn remaining_ratio(minimum: Option<f64>, ratio: Option<f64>) -> Option<f64> {
    let (minimum, ratio) = (minimum?, ratio?);
    Some((minimum - ratio).max(0.0))
}

fn remaining_seed_time(minimum: Option<i64>, seconds: Option<i64>) -> Option<i64> {
    let (minimum, seconds) = (minimum?, seconds?);
    Some((minimum - seconds).max(0))
}

/// Evaluates one group against the live torrents of its client. `live` is
/// `None` when the client could not be reached.
pub(crate) fn evaluate(
    group: &SeedingGroup,
    live: Option<&HashMap<String, Torrent>>,
) -> Evaluation {
    let Some(live) = live else {
        return Evaluation {
            status: "unknown",
            reason: Some("unreachable"),
            closed: false,
            torrent_state: None,
            ratio: None,
            seeding_time_seconds: None,
            remaining_ratio: None,
            remaining_seed_time_seconds: None,
            alert_event: None,
        };
    };
    let key = db::downloads::client_item_key(
        &group.representative.client.kind,
        &group.representative.download.client_download_id,
    );
    let Some(torrent) = live.get(&key) else {
        if group.met {
            return Evaluation {
                status: "met",
                reason: None,
                closed: true,
                torrent_state: None,
                ratio: None,
                seeding_time_seconds: None,
                remaining_ratio: None,
                remaining_seed_time_seconds: None,
                alert_event: None,
            };
        }
        return Evaluation {
            status: "atRisk",
            reason: Some("missing"),
            closed: false,
            torrent_state: None,
            ratio: None,
            seeding_time_seconds: None,
            remaining_ratio: None,
            remaining_seed_time_seconds: None,
            alert_event: group.seen.then_some(SEEDING_DISAPPEARED),
        };
    };
    let ratio = torrent.ratio.is_finite().then_some(torrent.ratio);
    let seeding_time_seconds = Some(torrent.seeding_time);
    let remaining_ratio = remaining_ratio(group.minimum_ratio, ratio);
    let remaining_seed_time_seconds =
        remaining_seed_time(group.minimum_seed_time_seconds, seeding_time_seconds);
    let torrent_state = Some(torrent.state.clone());
    if group.met || group.is_met_by(torrent) {
        return Evaluation {
            status: "met",
            reason: None,
            closed: false,
            torrent_state,
            ratio,
            seeding_time_seconds,
            remaining_ratio: group.minimum_ratio.map(|_| 0.0),
            remaining_seed_time_seconds: group.minimum_seed_time_seconds.map(|_| 0),
            alert_event: None,
        };
    }
    match risk_reason(torrent) {
        Some(reason) => Evaluation {
            status: "atRisk",
            reason: Some(reason),
            closed: false,
            torrent_state,
            ratio,
            seeding_time_seconds,
            remaining_ratio,
            remaining_seed_time_seconds,
            alert_event: Some(SEEDING_STOPPED),
        },
        None => Evaluation {
            status: "open",
            reason: None,
            closed: false,
            torrent_state,
            ratio,
            seeding_time_seconds,
            remaining_ratio,
            remaining_seed_time_seconds,
            alert_event: None,
        },
    }
}

/// Fetches the torrents of one qBittorrent client, keyed by the stored client
/// item form. `None` when the client cannot be reached or refuses the listing.
pub(crate) async fn fetch_torrents(
    state: &AppState,
    client: &db::entities::download_clients::Model,
) -> Option<HashMap<String, Torrent>> {
    let connected = match connect(state, client) {
        Ok(connected) => connected,
        Err(problem) => {
            tracing::warn!(
                client_id = client.id,
                detail = %problem.title,
                "seeding sweep cannot reach the client"
            );
            return None;
        }
    };
    let ConnectedClient::Qbittorrent(qb) = connected else {
        return None;
    };
    match qb.torrents(&client.category).await {
        Ok(torrents) => Some(
            torrents
                .into_iter()
                .map(|torrent| {
                    (
                        db::downloads::client_item_key(&client.kind, &torrent.hash),
                        torrent,
                    )
                })
                .collect(),
        ),
        Err(error) => {
            tracing::warn!(client_id = client.id, %error, "seeding sweep cannot list torrents");
            None
        }
    }
}

fn item_from_group(group: &SeedingGroup, evaluation: Evaluation) -> SeedingItem {
    let row = &group.representative;
    let SeedingDownload {
        download,
        client,
        movie_id,
        show_id,
        title,
        year,
        indexer_name,
        cross_seed,
        source_download_id,
        source_hash,
        ..
    } = row;
    SeedingItem {
        id: download.id,
        movie_id: *movie_id,
        movie_title: movie_id.map(|_| title.clone()),
        movie_year: movie_id.map(|_| *year),
        show_id: *show_id,
        show_title: show_id.map(|_| title.clone()),
        release_title: download.release_title.clone(),
        download_client_id: client.id,
        download_client_name: client.name.clone(),
        indexer_id: download.indexer_id,
        indexer_name: indexer_name.clone(),
        torrent_hash: db::downloads::client_item_key(&client.kind, &download.client_download_id),
        cross_seed: *cross_seed,
        source_download_id: *source_download_id,
        source_hash: source_hash.clone(),
        status: evaluation.status.to_owned(),
        reason: evaluation.reason.map(str::to_owned),
        torrent_state: evaluation.torrent_state,
        ratio: evaluation.ratio,
        seeding_time_seconds: evaluation.seeding_time_seconds,
        minimum_ratio: group.minimum_ratio,
        minimum_seed_time_seconds: group.minimum_seed_time_seconds,
        rule: group.rule.as_str().to_owned(),
        remaining_ratio: evaluation.remaining_ratio,
        remaining_seed_time_seconds: evaluation.remaining_seed_time_seconds,
    }
}

fn alert_payload(group: &SeedingGroup, evaluation: &Evaluation) -> Value {
    let row = &group.representative;
    let mut payload = match (row.movie_id, row.show_id) {
        (Some(movie_id), _) => json!({
            "movieId": movie_id,
            "movieTitle": row.title,
            "movieYear": row.year,
        }),
        (None, Some(show_id)) => json!({
            "showId": show_id,
            "showTitle": row.title,
        }),
        (None, None) => json!({ "title": row.title }),
    };
    payload["downloadId"] = json!(row.download.id);
    payload["releaseTitle"] = json!(row.download.release_title);
    payload["downloadClientId"] = json!(row.client.id);
    payload["downloadClientName"] = json!(row.client.name);
    payload["indexerId"] = json!(row.download.indexer_id);
    payload["indexerName"] = json!(row.indexer_name);
    payload["torrentHash"] = json!(db::downloads::client_item_key(
        &row.client.kind,
        &row.download.client_download_id
    ));
    payload["reason"] = json!(evaluation.reason);
    payload["torrentState"] = json!(evaluation.torrent_state);
    payload["ratio"] = json!(evaluation.ratio);
    payload["seedingTimeSeconds"] = json!(evaluation.seeding_time_seconds);
    payload["minimumRatio"] = json!(group.minimum_ratio);
    payload["minimumSeedTimeSeconds"] = json!(group.minimum_seed_time_seconds);
    payload["rule"] = json!(group.rule.as_str());
    payload["remainingRatio"] = json!(evaluation.remaining_ratio);
    payload["remainingSeedTimeSeconds"] = json!(evaluation.remaining_seed_time_seconds);
    payload
}

/// Records what the sweep saw, sends the stopped or disappeared notification
/// for every torrent whose alert changed, and clears the alert when the
/// torrent seeds again or meets its obligation. An unreachable client leaves
/// the stored state unchanged and sends nothing. Returns the client items
/// whose met write failed, so the sweep does not delete them and turn a missed
/// write into a false disappeared alert later.
pub(crate) async fn check_alerts(
    state: &AppState,
    rows: Vec<SeedingDownload>,
    torrents_by_client: &HashMap<i32, Option<HashMap<String, Torrent>>>,
) -> HashSet<(i32, String)> {
    let mut failed_met = HashSet::new();
    for mut group in group_seeding_rows(rows) {
        let client_id = group.representative.client.id;
        let key = db::downloads::client_item_key(
            &group.representative.client.kind,
            &group.representative.download.client_download_id,
        );
        let cross_seed = group.representative.cross_seed;
        let live = match torrents_by_client.get(&client_id) {
            Some(Some(live)) => live,
            _ => continue,
        };
        if let Some(torrent) = live.get(&key) {
            if group.met {
                if !group.seen {
                    let saved = if cross_seed {
                        db::cross_seeds::mark_seeding_seen(&state.db, &group.row_ids).await
                    } else {
                        db::downloads::mark_seeding_seen(&state.db, &group.row_ids).await
                    };
                    match saved {
                        Ok(()) => group.seen = true,
                        Err(error) => tracing::warn!(
                            client_id,
                            torrent = %key,
                            %error,
                            "could not record the seeding torrent as seen"
                        ),
                    }
                }
            } else if group.is_met_by(torrent) {
                let saved = if cross_seed {
                    db::cross_seeds::mark_seeding_met(&state.db, &group.row_ids).await
                } else {
                    db::downloads::mark_seeding_met(&state.db, &group.row_ids).await
                };
                match saved {
                    Ok(()) => {
                        group.seen = true;
                        group.met = true;
                    }
                    Err(error) => {
                        tracing::warn!(
                            client_id,
                            torrent = %key,
                            %error,
                            "could not record the seeding obligation as met; skipping its removal"
                        );
                        failed_met.insert((client_id, key.clone()));
                    }
                }
            } else if !group.seen {
                let saved = if cross_seed {
                    db::cross_seeds::mark_seeding_seen(&state.db, &group.row_ids).await
                } else {
                    db::downloads::mark_seeding_seen(&state.db, &group.row_ids).await
                };
                match saved {
                    Ok(()) => group.seen = true,
                    Err(error) => tracing::warn!(
                        client_id,
                        torrent = %key,
                        %error,
                        "could not record the seeding torrent as seen"
                    ),
                }
            }
        }
        let evaluation = evaluate(&group, Some(live));
        let current = group.alert.as_deref();
        let id = group.representative.download.id;
        if let Some(event) = evaluation.alert_event {
            if current == Some(event) && group.alert_synced {
                continue;
            }
            let saved = if cross_seed {
                db::cross_seeds::set_seeding_alert(&state.db, &group.row_ids, Some(event)).await
            } else {
                db::downloads::set_seeding_alert(&state.db, &group.row_ids, Some(event)).await
            };
            if let Err(error) = saved {
                tracing::warn!(download_id = id, %error, "could not store the seeding alert");
                continue;
            }
            if current != Some(event) {
                crate::notifications::notify(state, event, alert_payload(&group, &evaluation))
                    .await;
            }
        } else if current.is_some() || !group.alert_synced {
            let saved = if cross_seed {
                db::cross_seeds::set_seeding_alert(&state.db, &group.row_ids, None).await
            } else {
                db::downloads::set_seeding_alert(&state.db, &group.row_ids, None).await
            };
            if let Err(error) = saved {
                tracing::warn!(download_id = id, %error, "could not clear the seeding alert");
            }
        }
    }
    failed_met
}

/// Every seeding torrent visible to the caller, filtered by `status` when
/// given. An unreachable client is reported as `unknown`.
#[utoipa::path(
    get,
    path = "/api/v1/seeding",
    operation_id = "list_seeding",
    tag = "queue",
    params(SeedingParams),
    responses(
        (status = 200, description = "Seeding torrents and their obligations", body = Vec<SeedingItem>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list_seeding(
    caller: Require<QueueRead>,
    State(state): State<AppState>,
    Query(params): Query<SeedingParams>,
) -> Result<Json<Vec<SeedingItem>>, Problem> {
    if let Some(status) = params.status.as_deref()
        && !STATUSES.contains(&status)
    {
        return Err(Problem::validation(
            "status",
            "must be open, met, atRisk or unknown",
        ));
    }
    let allowed = allowed_root_folders(&state, &caller, Permission::QueueRead).await?;
    let clients = db::download_clients::list(&state.db)
        .await
        .map_err(failed)?;
    let qb_clients: Vec<db::entities::download_clients::Model> = clients
        .into_iter()
        .map(|client| client.model)
        .filter(|client| client.kind == "qbittorrent")
        .collect();
    let client_map: HashMap<i32, db::entities::download_clients::Model> = qb_clients
        .iter()
        .map(|client| (client.id, client.clone()))
        .collect();
    let client_ids: Vec<i32> = qb_clients.iter().map(|client| client.id).collect();
    let mut rows = db::downloads::list_seeding_for_clients(&state.db, &client_ids)
        .await
        .map_err(failed)?;
    if let Some(allowed) = allowed {
        rows.retain(|row| allowed.contains(&row.root_folder_id));
    }
    let groups = group_seeding_rows(rows);
    let mut torrents_by_client: HashMap<i32, Option<HashMap<String, Torrent>>> = HashMap::new();
    let mut seen: HashSet<i32> = HashSet::new();
    for group in &groups {
        let client_id = group.representative.client.id;
        if !seen.insert(client_id) {
            continue;
        }
        let live = match client_map.get(&client_id) {
            Some(client) if client.enabled => fetch_torrents(&state, client).await,
            _ => None,
        };
        torrents_by_client.insert(client_id, live);
    }
    let items = groups
        .iter()
        .filter_map(|group| {
            let live = torrents_by_client
                .get(&group.representative.client.id)
                .and_then(Option::as_ref);
            let evaluation = evaluate(group, live);
            if evaluation.closed {
                return None;
            }
            Some(item_from_group(group, evaluation))
        })
        .filter(|item| {
            params
                .status
                .as_deref()
                .is_none_or(|status| item.status == status)
        })
        .collect();
    Ok(Json(items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_values_are_clamped_at_zero() {
        assert_eq!(remaining_ratio(Some(1.5), Some(0.5)), Some(1.0));
        assert_eq!(remaining_ratio(Some(1.5), Some(2.0)), Some(0.0));
        assert_eq!(remaining_ratio(None, Some(1.0)), None);
        assert_eq!(remaining_ratio(Some(1.0), None), None);
        assert_eq!(remaining_seed_time(Some(3600), Some(1000)), Some(2600));
        assert_eq!(remaining_seed_time(Some(3600), Some(7200)), Some(0));
        assert_eq!(remaining_seed_time(None, Some(1)), None);
    }

    #[test]
    fn risk_reason_names_paused_stopped_and_failed_states() {
        let torrent = |state: &str| Torrent {
            state: state.to_owned(),
            ..Torrent::default()
        };
        assert_eq!(risk_reason(&torrent("pausedUP")), Some("paused"));
        assert_eq!(risk_reason(&torrent("pausedDL")), Some("paused"));
        assert_eq!(risk_reason(&torrent("stoppedUP")), Some("stopped"));
        assert_eq!(risk_reason(&torrent("error")), Some("stopped"));
        assert_eq!(risk_reason(&torrent("uploading")), None);
        assert_eq!(risk_reason(&torrent("queuedUP")), None);
    }
}
