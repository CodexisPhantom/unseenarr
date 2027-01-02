//! Cross-seed results and manual scans (issue #747, docs/05-api.md).
//!
//! Results are the checked releases stored in `cross_seeds`, enriched with
//! their source download, media title, client and target indexer. A scan runs
//! one source download or every source download now.

use std::collections::{BTreeSet, HashMap};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::permission::Permission;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{QueueRead, Require, SystemTasks, allowed_root_folders};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;

const STATES: [&str; 5] = ["adding", "seeding", "incomplete", "rejected", "failed"];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "cross-seed results");
    Problem::internal()
}

fn scan_failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "cross-seed scan");
    Problem::internal()
}

/// Query of `GET /api/v1/cross-seeds`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedParams {
    /// Only rows in this state: `adding`, `seeding`, `incomplete`, `rejected`
    /// or `failed`.
    state: Option<String>,
    /// Only rows of this source download.
    download_id: Option<i32>,
}

/// One checked target release with the source download it was matched from.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedItem {
    pub id: i32,
    /// The source download row, null when that row was deleted.
    pub source_download_id: Option<i32>,
    pub source_release_title: String,
    pub source_hash: String,
    pub source_indexer_id: Option<i32>,
    pub source_indexer_name: Option<String>,
    /// Set for a movie source, `null` otherwise.
    pub movie_id: Option<i32>,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    /// Set for a show source, `null` otherwise.
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    pub show_year: Option<i32>,
    pub download_client_id: Option<i32>,
    pub download_client_name: Option<String>,
    pub target_indexer_id: Option<i32>,
    pub target_indexer_name: String,
    pub target_guid: String,
    pub target_release_title: String,
    pub target_info_hash: Option<String>,
    pub target_save_path: Option<String>,
    /// `exact`, `renamed`, `partial` or `no match`, when the files were compared.
    pub match_kind: Option<String>,
    /// `adding`, `seeding`, `incomplete`, `rejected` or `failed`.
    pub state: String,
    /// Why the match was rejected or failed, otherwise null.
    pub reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One finished download that may be cross-seeded, with its scan markers.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedSource {
    pub download_id: i32,
    pub movie_id: Option<i32>,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    pub show_year: Option<i32>,
    pub release_title: String,
    pub download_client_id: Option<i32>,
    pub download_client_name: Option<String>,
    pub source_hash: String,
    /// When the completion-triggered search last ran for this source.
    pub searched_at: Option<String>,
    /// When a scan last visited this source.
    pub scanned_at: Option<String>,
    /// Number of target releases checked for this source.
    pub match_count: i64,
    /// Number of those releases rejected.
    pub rejected_count: i64,
}

struct Lookup {
    downloads: HashMap<i32, db::entities::downloads::Model>,
    movies: HashMap<i32, db::entities::movies::Model>,
    shows: HashMap<i32, db::entities::shows::Model>,
    clients: HashMap<i32, String>,
    indexers: HashMap<i32, String>,
}

impl Lookup {
    async fn load(
        state: &AppState,
        downloads: Vec<db::entities::downloads::Model>,
    ) -> Result<Self, Problem> {
        let movie_ids: Vec<i32> = downloads.iter().filter_map(|row| row.movie_id).collect();
        let show_ids: Vec<i32> = downloads.iter().filter_map(|row| row.show_id).collect();
        let movies = db::movies::find_by_ids(&state.db, &movie_ids)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|movie| (movie.model.id, movie.model))
            .collect();
        let shows = db::shows::find_by_ids(&state.db, &show_ids)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|show| (show.id, show))
            .collect();
        let clients = db::download_clients::list(&state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|client| (client.model.id, client.model.name))
            .collect();
        let indexers = db::indexers::list(&state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|indexer| (indexer.model.id, indexer.model.name))
            .collect();
        let downloads = downloads
            .into_iter()
            .map(|download| (download.id, download))
            .collect();
        Ok(Self {
            downloads,
            movies,
            shows,
            clients,
            indexers,
        })
    }

    fn visible_in(&self, download_id: i32, allowed: Option<&BTreeSet<i32>>) -> bool {
        let Some(allowed) = allowed else {
            return true;
        };
        let Some(download) = self.downloads.get(&download_id) else {
            return false;
        };
        let root_folder_id = download
            .movie_id
            .and_then(|id| self.movies.get(&id))
            .map(|movie| movie.root_folder_id)
            .or_else(|| {
                download
                    .show_id
                    .and_then(|id| self.shows.get(&id))
                    .map(|show| show.root_folder_id)
            });
        root_folder_id.is_some_and(|id| allowed.contains(&id))
    }
}

/// Every checked cross-seed match visible to the caller, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/cross-seeds",
    operation_id = "list_cross_seeds",
    tag = "queue",
    params(CrossSeedParams),
    responses(
        (status = 200, description = "Checked cross-seed matches", body = Vec<CrossSeedItem>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list_cross_seeds(
    caller: Require<QueueRead>,
    State(state): State<AppState>,
    Query(params): Query<CrossSeedParams>,
) -> Result<Json<Vec<CrossSeedItem>>, Problem> {
    if let Some(state_name) = params.state.as_deref()
        && !STATES.contains(&state_name)
    {
        return Err(Problem::validation(
            "state",
            "must be adding, seeding, incomplete, rejected or failed",
        ));
    }
    let allowed = allowed_root_folders(&state, &caller, Permission::QueueRead).await?;
    let rows = db::cross_seeds::list_all(&state.db).await.map_err(failed)?;
    let source_ids: Vec<i32> = rows
        .iter()
        .filter_map(|row| row.source_download_id)
        .collect();
    let sources = db::downloads::find_by_ids(&state.db, &source_ids)
        .await
        .map_err(failed)?;
    let lookup = Lookup::load(&state, sources).await?;

    let items = rows
        .into_iter()
        .filter(|row| {
            params
                .state
                .as_deref()
                .is_none_or(|state_name| row.state == state_name)
        })
        .filter(|row| {
            params
                .download_id
                .is_none_or(|id| row.source_download_id == Some(id))
        })
        .filter(|row| match &allowed {
            None => true,
            Some(allowed) => row
                .source_download_id
                .is_some_and(|id| lookup.visible_in(id, Some(allowed))),
        })
        .map(|row| {
            let source = row
                .source_download_id
                .and_then(|id| lookup.downloads.get(&id));
            let movie = source
                .and_then(|download| download.movie_id)
                .and_then(|id| lookup.movies.get(&id));
            let show = source
                .and_then(|download| download.show_id)
                .and_then(|id| lookup.shows.get(&id));
            let source_indexer_id = row
                .source_indexer_id
                .or_else(|| source.and_then(|download| download.indexer_id));
            CrossSeedItem {
                id: row.id,
                source_download_id: row.source_download_id,
                source_release_title: row.source_release_title,
                source_hash: row.source_hash,
                source_indexer_id,
                source_indexer_name: source_indexer_id
                    .and_then(|id| lookup.indexers.get(&id).cloned()),
                movie_id: movie.map(|movie| movie.id),
                movie_title: movie.map(|movie| movie.title.clone()),
                movie_year: movie.map(|movie| movie.year),
                show_id: show.map(|show| show.id),
                show_title: show.map(|show| show.title.clone()),
                show_year: show.map(|show| show.year),
                download_client_id: row.download_client_id,
                download_client_name: row
                    .download_client_id
                    .and_then(|id| lookup.clients.get(&id).cloned()),
                target_indexer_id: row.target_indexer_id,
                target_indexer_name: row.target_indexer_name,
                target_guid: row.target_guid,
                target_release_title: row.target_release_title,
                target_info_hash: row.target_info_hash,
                target_save_path: row.target_save_path,
                match_kind: row.match_kind,
                state: row.state,
                reason: row.reason,
                created_at: row.created_at,
                updated_at: row.updated_at,
            }
        })
        .collect();
    Ok(Json(items))
}

/// Every finished source download visible to the caller, with scan markers
/// and match counts. Used to scan one download and to show the list.
#[utoipa::path(
    get,
    path = "/api/v1/cross-seeds/sources",
    operation_id = "list_cross_seed_sources",
    tag = "queue",
    responses(
        (status = 200, description = "Cross-seed source downloads", body = Vec<CrossSeedSource>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_cross_seed_sources(
    caller: Require<QueueRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<CrossSeedSource>>, Problem> {
    let allowed = allowed_root_folders(&state, &caller, Permission::QueueRead).await?;
    let downloads = db::cross_seeds::list_source_downloads(&state.db)
        .await
        .map_err(failed)?;
    let lookup = Lookup::load(&state, downloads.clone()).await?;
    let tracking = db::cross_seeds::source_tracking(&state.db)
        .await
        .map_err(failed)?;
    let rows = db::cross_seeds::list_all(&state.db).await.map_err(failed)?;
    let mut match_counts: HashMap<i32, (i64, i64)> = HashMap::new();
    for row in &rows {
        let Some(download_id) = row.source_download_id else {
            continue;
        };
        let entry = match_counts.entry(download_id).or_default();
        entry.0 += 1;
        if row.state == "rejected" {
            entry.1 += 1;
        }
    }
    let mut sources: Vec<CrossSeedSource> = downloads
        .into_iter()
        .filter(|download| lookup.visible_in(download.id, allowed.as_ref()))
        .map(|download| {
            let movie = download.movie_id.and_then(|id| lookup.movies.get(&id));
            let show = download.show_id.and_then(|id| lookup.shows.get(&id));
            let marker = tracking.get(&download.id);
            let (match_count, rejected_count) =
                match_counts.get(&download.id).copied().unwrap_or_default();
            CrossSeedSource {
                download_id: download.id,
                movie_id: movie.map(|movie| movie.id),
                movie_title: movie.map(|movie| movie.title.clone()),
                movie_year: movie.map(|movie| movie.year),
                show_id: show.map(|show| show.id),
                show_title: show.map(|show| show.title.clone()),
                show_year: show.map(|show| show.year),
                release_title: download.release_title.clone(),
                download_client_id: download.download_client_id,
                download_client_name: download
                    .download_client_id
                    .and_then(|id| lookup.clients.get(&id).cloned()),
                source_hash: download.client_download_id.to_ascii_lowercase(),
                searched_at: marker.and_then(|marker| marker.searched_at.clone()),
                scanned_at: marker.and_then(|marker| marker.scanned_at.clone()),
                match_count,
                rejected_count,
            }
        })
        .collect();
    sources.sort_by_key(|source| std::cmp::Reverse(source.download_id));
    Ok(Json(sources))
}

/// The scan to start: one source download, or every source when `downloadId`
/// is absent.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedScanRequest {
    /// Source download to scan. Absent scans every source download.
    download_id: Option<i32>,
}

/// What a scan did: the number of source downloads visited.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CrossSeedScanResult {
    pub scanned: i64,
}

/// Scans one source download or every source download now. A disabled feature
/// or a paused automation scans nothing.
#[utoipa::path(
    post,
    path = "/api/v1/cross-seeds/scan",
    operation_id = "scan_cross_seeds",
    tag = "queue",
    request_body = CrossSeedScanRequest,
    responses(
        (status = 200, description = "The scan finished", body = CrossSeedScanResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such source download", body = Problem),
        (status = 422, description = "Malformed request", body = Problem),
    )
)]
pub async fn scan_cross_seeds(
    caller: Require<SystemTasks>,
    State(state): State<AppState>,
    ip: ClientIp,
    body: Bytes,
) -> Result<Json<CrossSeedScanResult>, Problem> {
    let request: CrossSeedScanRequest = if body.is_empty() {
        CrossSeedScanRequest { download_id: None }
    } else {
        serde_json::from_slice(&body).map_err(|error| {
            let mut problem = Problem::validation(
                "downloadId",
                "must be a JSON object with an optional download id",
            );
            problem.detail = Some(format!("The request body could not be read: {error}"));
            problem
        })?
    };
    let (scanned, target) = if let Some(download_id) = request.download_id {
        if db::downloads::find(&state.db, download_id)
            .await
            .map_err(failed)?
            .is_none()
        {
            return Err(Problem::not_found());
        }
        let scanned = i64::from(
            crate::cross_seed::scan_download(&state, download_id)
                .await
                .map_err(scan_failed)?,
        );
        (scanned, download_id.to_string())
    } else {
        let scanned = crate::cross_seed::scan_all(&state)
            .await
            .map_err(scan_failed)?;
        (i64::try_from(scanned).unwrap_or(i64::MAX), "all".to_owned())
    };
    let event = Event::new("cross_seed.scanned")
        .target("cross_seed", target)
        .data(json!({"downloadId": request.download_id, "scanned": scanned}));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(CrossSeedScanResult { scanned }))
}
