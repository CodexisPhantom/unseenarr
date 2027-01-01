//! Indexer request history (issue #723, docs/04-database.md,
//! docs/05-api.md). One row records one search, RSS, grab or caps request.
//! Writes are best effort: one background task drains a bounded queue and a
//! failed or dropped write never slows or fails the search or grab that
//! produced it.

use std::time::Instant;

use axum::Json;
use axum::extract::{Query, State};
use chrono::{TimeDelta, Utc};
use db::indexer_history::{Entry, Filter, Kind, Outcome, Source};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use unseenarr_core::indexer::{
    Caps, DownloadedRelease, FeedMode, FeedPage, Indexer, IndexerError, IndexerRelease, MovieQuery,
    PageRequest, TvQuery,
};
use unseenarr_core::scoring::Protocol;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{IndexersRead, Require};
use crate::error::Problem;

const DEFAULT_PAGE_SIZE: u64 = 50;
const MAX_PAGE_SIZE: u64 = 500;
/// Entries queued for the single history writer task.
const QUEUE_CAPACITY: usize = 1024;

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "indexer history");
    Problem::internal()
}

fn elapsed_ms(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

fn result_count(len: usize) -> i32 {
    i32::try_from(len).unwrap_or(i32::MAX)
}

/// One background writer drains a bounded queue in order. A full or closed
/// queue drops the row with a warning instead of blocking the caller.
#[derive(Clone)]
pub(crate) struct HistoryWriter {
    sender: mpsc::Sender<Entry>,
}

impl HistoryWriter {
    pub(crate) fn start(db: db::DatabaseConnection) -> Self {
        let (sender, mut receiver) = mpsc::channel(QUEUE_CAPACITY);
        tokio::spawn(async move {
            while let Some(entry) = receiver.recv().await {
                if let Err(error) = db::indexer_history::insert(&db, entry).await {
                    tracing::warn!(%error, "could not record indexer history");
                }
            }
        });
        Self { sender }
    }

    pub(crate) fn record(&self, entry: Entry) {
        match self.sender.try_send(entry) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!("indexer history queue is full; dropping a row");
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::warn!("indexer history writer is closed; dropping a row");
            }
        }
    }
}

/// Records one grab attempt under the release's indexer.
pub(crate) fn record_grab(
    writer: &HistoryWriter,
    indexer_id: Option<i32>,
    indexer_name: &str,
    source: Source,
    started: Instant,
    succeeded: bool,
) {
    writer.record(Entry {
        indexer_id,
        indexer_name: indexer_name.to_owned(),
        kind: Kind::Grab,
        source,
        result_count: None,
        duration_ms: elapsed_ms(started),
        outcome: if succeeded {
            Outcome::Ok
        } else {
            Outcome::Failed
        },
        created_at: db::now(),
    });
}

/// Wraps an indexer client so every caps, search and RSS request it makes
/// writes one history row with its duration, outcome and result count. The
/// indexer test records one caps row. `download` is not recorded here: the
/// grab path records the whole grab attempt once.
pub(crate) fn recorded_client(
    writer: HistoryWriter,
    inner: Box<dyn Indexer>,
    indexer_id: i32,
    indexer_name: String,
    source: Source,
) -> Box<dyn Indexer> {
    Box::new(RecordingIndexer {
        inner,
        writer,
        indexer_id,
        indexer_name,
        source,
    })
}

struct RecordingIndexer {
    inner: Box<dyn Indexer>,
    writer: HistoryWriter,
    indexer_id: i32,
    indexer_name: String,
    source: Source,
}

impl RecordingIndexer {
    fn record(&self, kind: Kind, started: Instant, result_count: Option<i32>, outcome: Outcome) {
        self.writer.record(Entry {
            indexer_id: Some(self.indexer_id),
            indexer_name: self.indexer_name.clone(),
            kind,
            source: self.source,
            result_count,
            duration_ms: elapsed_ms(started),
            outcome,
            created_at: db::now(),
        });
    }

    fn record_list<T>(&self, kind: Kind, started: Instant, result: &Result<Vec<T>, IndexerError>) {
        let (count, outcome) = match result {
            Ok(items) => (Some(result_count(items.len())), Outcome::Ok),
            Err(_) => (None, Outcome::Failed),
        };
        self.record(kind, started, count, outcome);
    }
}

#[async_trait::async_trait]
impl Indexer for RecordingIndexer {
    fn protocol(&self) -> Protocol {
        self.inner.protocol()
    }

    async fn caps(&self) -> Result<Caps, IndexerError> {
        let started = Instant::now();
        let result = self.inner.caps().await;
        let outcome = if result.is_ok() {
            Outcome::Ok
        } else {
            Outcome::Failed
        };
        self.record(Kind::Caps, started, None, outcome);
        result
    }

    async fn search_movie(
        &self,
        caps: &Caps,
        query: &MovieQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self.inner.search_movie(caps, query).await;
        self.record_list(Kind::Search, started, &result);
        result
    }

    async fn search_tv(
        &self,
        caps: &Caps,
        query: &TvQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self.inner.search_tv(caps, query).await;
        self.record_list(Kind::Search, started, &result);
        result
    }

    async fn search_text(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self.inner.search_text(caps, query, category_ids).await;
        self.record_list(Kind::Search, started, &result);
        result
    }

    async fn search_movie_page(
        &self,
        caps: &Caps,
        query: &MovieQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self.inner.search_movie_page(caps, query, page).await;
        self.record_list(Kind::Search, started, &result);
        result
    }

    async fn search_tv_page(
        &self,
        caps: &Caps,
        query: &TvQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self.inner.search_tv_page(caps, query, page).await;
        self.record_list(Kind::Search, started, &result);
        result
    }

    async fn search_text_page(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self
            .inner
            .search_text_page(caps, query, category_ids, page)
            .await;
        self.record_list(Kind::Search, started, &result);
        result
    }

    async fn latest(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self.inner.latest(caps, category_ids, offset).await;
        match &result {
            Ok(page) => {
                let count = result_count(page.releases.len());
                self.record(Kind::Rss, started, Some(count), Outcome::Ok);
            }
            Err(_) => self.record(Kind::Rss, started, None, Outcome::Failed),
        }
        result
    }

    async fn latest_page(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        page: PageRequest,
        mode: FeedMode,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        let started = Instant::now();
        let result = self.inner.latest_page(caps, category_ids, page, mode).await;
        match &result {
            Ok(page) => {
                let count = result_count(page.releases.len());
                self.record(Kind::Rss, started, Some(count), Outcome::Ok);
            }
            Err(_) => self.record(Kind::Rss, started, None, Outcome::Failed),
        }
        result
    }

    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        self.inner.download(release).await
    }

    async fn download_release(
        &self,
        release: &IndexerRelease,
    ) -> Result<DownloadedRelease, IndexerError> {
        self.inner.download_release(release).await
    }

    async fn test(&self) -> Result<Caps, IndexerError> {
        let started = Instant::now();
        let result = self.inner.test().await;
        let outcome = if result.is_ok() {
            Outcome::Ok
        } else {
            Outcome::Failed
        };
        self.record(Kind::Caps, started, None, outcome);
        result
    }
}

/// Query of `GET /api/v1/indexers/history`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct IndexerHistoryParams {
    /// Only rows of this indexer.
    indexer_id: Option<i32>,
    /// Only rows of this kind: `search`, `rss`, `grab`, `login` or `caps`.
    kind: Option<String>,
    /// Only rows from this source: `interactive`, `automatic`, `rss`, `test`,
    /// `sonarr`, `radarr`, `lidarr`, `readarr`, `whisparr`, `prowlarr` or
    /// `other`.
    source: Option<String>,
    /// Only rows with this outcome: `ok` or `failed`.
    outcome: Option<String>,
    /// Starts at 1.
    page: Option<u64>,
    /// 1 to 500. Default 50.
    page_size: Option<u64>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerHistoryItem {
    pub id: i32,
    /// Null after the indexer is deleted; `indexerName` keeps the name.
    pub indexer_id: Option<i32>,
    pub indexer_name: String,
    /// `search`, `rss`, `grab`, `login` or `caps`.
    pub kind: String,
    /// `interactive`, `automatic`, `rss`, `test`, `sonarr`, `radarr`,
    /// `lidarr`, `readarr`, `whisparr`, `prowlarr` or `other`.
    pub source: String,
    /// Releases a search or RSS request returned; null for the other kinds.
    pub result_count: Option<i32>,
    pub duration_ms: i64,
    /// `ok` or `failed`.
    pub outcome: String,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerHistoryPage {
    pub items: Vec<IndexerHistoryItem>,
    pub page: u64,
    pub page_size: u64,
    pub total: u64,
}

/// One page of indexer request history, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/indexers/history",
    operation_id = "list_indexer_history",
    tag = "indexers",
    params(IndexerHistoryParams),
    responses(
        (status = 200, description = "One page of indexer history rows", body = IndexerHistoryPage),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list_history(
    _: Require<IndexersRead>,
    State(state): State<AppState>,
    Query(params): Query<IndexerHistoryParams>,
) -> Result<Json<IndexerHistoryPage>, Problem> {
    let page = params.page.unwrap_or(1);
    let page_size = params.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if page == 0 {
        return Err(Problem::validation("page", "starts at 1"));
    }
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err(Problem::validation("pageSize", "must be 1 to 500"));
    }
    let kind = match params.kind.as_deref() {
        Some(value) => Some(Kind::parse(value).ok_or_else(|| {
            Problem::validation("kind", "must be search, rss, grab, login or caps")
        })?),
        None => None,
    };
    let source = match params.source.as_deref() {
        Some(value) => Some(Source::parse(value).ok_or_else(|| {
            Problem::validation(
                "source",
                "must be interactive, automatic, rss, test, sonarr, radarr, lidarr, readarr, whisparr, prowlarr or other",
            )
        })?),
        None => None,
    };
    let outcome = match params.outcome.as_deref() {
        Some(value) => Some(
            Outcome::parse(value)
                .ok_or_else(|| Problem::validation("outcome", "must be ok or failed"))?,
        ),
        None => None,
    };
    let filter = Filter {
        indexer_id: params.indexer_id,
        kind,
        source,
        outcome,
    };
    let (rows, total) = db::indexer_history::list_page(&state.db, &filter, page, page_size)
        .await
        .map_err(failed)?;
    let items = rows
        .into_iter()
        .map(|row| IndexerHistoryItem {
            id: row.id,
            indexer_id: row.indexer_id,
            indexer_name: row.indexer_name,
            kind: row.kind,
            source: row.source,
            result_count: row.result_count,
            duration_ms: row.duration_ms,
            outcome: row.outcome,
            created_at: row.created_at,
        })
        .collect();
    Ok(Json(IndexerHistoryPage {
        items,
        page,
        page_size,
        total,
    }))
}

/// Query of `GET /api/v1/indexers/statistics`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct IndexerStatisticsParams {
    /// Window to aggregate: `hour`, `day`, `week`, `month` or `all`. Default `day`.
    period: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LimitUse {
    /// Query reservations counted against the limit in the window.
    pub queries: u64,
    /// Grab reservations counted against the limit in the window.
    pub grabs: u64,
    /// The configured query limit, zero when unlimited.
    pub query_limit: i32,
    /// The window the query limit counts over: `hour` or `day`.
    pub query_period: String,
    /// The configured grab limit, zero when unlimited.
    pub grab_limit: i32,
    /// The window the grab limit counts over: `hour` or `day`.
    pub grab_period: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerStat {
    pub indexer_id: i32,
    pub indexer_name: String,
    /// History rows other than grabs.
    pub queries: u64,
    /// History rows of kind `grab`.
    pub grabs: u64,
    /// Failed history rows of any kind.
    pub failures: u64,
    /// Mean duration of query rows in milliseconds, including failed rows;
    /// zero with no queries.
    pub average_answer_ms: f64,
    /// Grabs in the window whose download in `downloads` ended in `imported`.
    pub imports: u64,
    /// Query and grab counts in the current UTC hour.
    pub current_hour: LimitUse,
    /// Query and grab counts in the current UTC day.
    pub current_day: LimitUse,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerStatistics {
    /// The requested period.
    pub period: String,
    /// Window start in UTC ISO 8601, or null for `all`.
    pub since: Option<String>,
    /// One entry per configured indexer, in name order.
    pub indexers: Vec<IndexerStat>,
}

fn period_delta(period: &str) -> Option<Option<TimeDelta>> {
    match period {
        "hour" => Some(Some(TimeDelta::hours(1))),
        "day" => Some(Some(TimeDelta::days(1))),
        "week" => Some(Some(TimeDelta::days(7))),
        "month" => Some(Some(TimeDelta::days(30))),
        "all" => Some(None),
        _ => None,
    }
}

/// Per-indexer request counts, failures, average answer time, imported grabs and current limit use.
#[utoipa::path(
    get,
    path = "/api/v1/indexers/statistics",
    operation_id = "get_indexer_statistics",
    tag = "indexers",
    params(IndexerStatisticsParams),
    responses(
        (status = 200, description = "Per-indexer statistics for the period", body = IndexerStatistics),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn statistics(
    _: Require<IndexersRead>,
    State(state): State<AppState>,
    Query(params): Query<IndexerStatisticsParams>,
) -> Result<Json<IndexerStatistics>, Problem> {
    let period = params.period.unwrap_or_else(|| "day".to_owned());
    let delta = period_delta(&period)
        .ok_or_else(|| Problem::validation("period", "must be hour, day, week, month or all"))?;
    let now = Utc::now();
    let format = "%Y-%m-%dT%H:%M:%S%.3fZ";
    let since = match delta {
        Some(delta) => {
            let start = now
                .checked_sub_signed(delta)
                .ok_or_else(|| Problem::validation("period", "is out of range"))?;
            Some(start.format(format).to_string())
        }
        None => None,
    };
    let indexers = db::indexers::list(&state.db).await.map_err(failed)?;
    let totals = db::indexer_history::totals(&state.db, since.as_deref())
        .await
        .map_err(failed)?;
    let imports = db::indexer_history::imports(&state.db, since.as_deref())
        .await
        .map_err(failed)?;
    let usage = |indexer_id: i32, kind: db::indexer_usage::Kind, period| {
        let count = state.indexer_limits.current(indexer_id, kind, period, now);
        u64::try_from(count).unwrap_or(0)
    };
    let rows = indexers
        .into_iter()
        .map(|indexer| {
            let id = indexer.model.id;
            let query_limit = indexer.model.query_limit;
            let query_period = indexer.model.query_limit_period;
            let grab_limit = indexer.model.grab_limit;
            let grab_period = indexer.model.grab_limit_period;
            let totals = totals.get(&id).copied().unwrap_or_default();
            let limit_use = |queries, grabs| LimitUse {
                queries,
                grabs,
                query_limit,
                query_period: query_period.clone(),
                grab_limit,
                grab_period: grab_period.clone(),
            };
            IndexerStat {
                indexer_id: id,
                indexer_name: indexer.model.name,
                queries: totals.queries,
                grabs: totals.grabs,
                failures: totals.failures,
                average_answer_ms: totals.average_answer_ms,
                imports: imports.get(&id).copied().unwrap_or(0),
                current_hour: limit_use(
                    usage(
                        id,
                        db::indexer_usage::Kind::Query,
                        db::indexer_usage::Period::Hour,
                    ),
                    usage(
                        id,
                        db::indexer_usage::Kind::Grab,
                        db::indexer_usage::Period::Hour,
                    ),
                ),
                current_day: limit_use(
                    usage(
                        id,
                        db::indexer_usage::Kind::Query,
                        db::indexer_usage::Period::Day,
                    ),
                    usage(
                        id,
                        db::indexer_usage::Kind::Grab,
                        db::indexer_usage::Period::Day,
                    ),
                ),
            }
        })
        .collect();
    Ok(Json(IndexerStatistics {
        period,
        since,
        indexers: rows,
    }))
}
