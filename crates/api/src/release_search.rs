//! Free-text search across indexers (issue #730, docs/05-api.md).
//!
//! Results stream as each indexer answers, and every result is cached under a
//! short-lived id so the browser never sees an indexer download URL. A result
//! with no library target is grabbed into its own client category and never
//! reaches the importer.

use std::convert::Infallible;
use std::pin::Pin;

use axum::Json;
use axum::extract::{Query, State};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Response, Sse};
use chrono::Utc;
use db::secret::decrypt;
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use unseenarr_core::indexer::{INDEXER_FLAG_FREELEECH, IndexerRelease};
use unseenarr_core::permission::Permission;
use unseenarr_core::scoring::{Protocol, normalize_release_title};
use unseenarr_core::search::{CachedRelease, CachedTarget};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Require, SearchRun, allowed_root_folders};
use crate::auth::hex;
use crate::error::Problem;
use crate::indexer_backoff::{IndexerFailure, record_failure, record_success, skipped_message};
use crate::indexer_factory::IndexerFactory;
use crate::releases::IndexerSearchError;

const MAX_QUERY_CHARS: usize = 256;
const MAX_MATCHES: usize = 5;
/// Most releases one free-text indexer answer caches, so a single large
/// answer cannot evict the rest of the search cache.
const MAX_RELEASES_PER_INDEXER: usize = 100;

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "release search");
    Problem::internal()
}

/// Query of `GET /api/v1/releases/search`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct FreeTextSearchParams {
    /// Text to search for, 1 to 256 characters after trimming.
    query: Option<String>,
    /// Comma-separated Newznab category ids. Empty searches every category.
    categories: Option<String>,
    /// Comma-separated indexer ids. Empty searches every enabled indexer
    /// with interactive search on.
    indexer_ids: Option<String>,
}

/// One indexer choice in the search form.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchIndexer {
    pub id: i32,
    pub name: String,
}

/// One standard Newznab category choice in the search form.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchCategory {
    pub id: i32,
    pub name: String,
}

/// Options for the free-text search form.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FreeTextSearchOptions {
    pub indexers: Vec<SearchIndexer>,
    pub categories: Vec<SearchCategory>,
}

impl FreeTextSearchOptions {
    fn new(indexers: Vec<SearchIndexer>) -> Self {
        Self {
            indexers,
            categories: standard_categories(),
        }
    }
}

fn standard_categories() -> Vec<SearchCategory> {
    const CATEGORIES: [(i32, &str); 8] = [
        (1000, "Console"),
        (2000, "Movies"),
        (3000, "Audio"),
        (4000, "Software"),
        (5000, "TV"),
        (6000, "XXX"),
        (7000, "Books"),
        (8000, "Other"),
    ];
    CATEGORIES
        .into_iter()
        .map(|(id, name)| SearchCategory {
            id,
            name: name.to_owned(),
        })
        .collect()
}

/// One library movie or show a result may be matched to.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMatch {
    /// `movie` or `show`.
    pub kind: String,
    pub id: i32,
    pub title: String,
    pub year: i32,
}

/// One free-text search result. Download URLs stay on the server.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FreeTextRelease {
    /// Short-lived cache id to pass to grab.
    pub id: String,
    pub guid: String,
    pub title: String,
    pub indexer_id: i32,
    pub indexer_name: String,
    pub size: Option<u64>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    /// UTC ISO 8601 publish timestamp, if reported by the indexer.
    pub published_at: Option<String>,
    pub age_hours: Option<f64>,
    /// `torrent` or `usenet`.
    pub protocol: String,
    pub categories: Vec<u32>,
    pub grabs: Option<u32>,
    pub files: Option<u32>,
    pub freeleech: bool,
    pub password_protected: bool,
    /// Library movies and shows this result can be grabbed for.
    pub library_matches: Vec<LibraryMatch>,
}

impl FreeTextRelease {
    pub(crate) fn from_indexer(
        release: &IndexerRelease,
        indexer_id: i32,
        indexer_name: &str,
        id: String,
        now: chrono::DateTime<Utc>,
        matches: Vec<LibraryMatch>,
    ) -> Self {
        let published = release.posted_at();
        let published_at = published.map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
        let age_hours = published.map(|dt| {
            let elapsed = (now.timestamp() - dt.timestamp()).max(0);
            elapsed as f64 / 3600.0
        });
        Self {
            id,
            guid: release.guid.clone(),
            title: release.title.clone(),
            indexer_id,
            indexer_name: indexer_name.to_owned(),
            size: release.size,
            seeders: release.seeders,
            leechers: release.leechers(),
            published_at,
            age_hours,
            protocol: release.protocol.as_str().to_owned(),
            categories: release.categories.clone(),
            grabs: release.grabs,
            files: release.files,
            freeleech: release.indexer_flags.contains(&INDEXER_FLAG_FREELEECH),
            password_protected: release.password_protected.unwrap_or(false),
            library_matches: matches,
        }
    }
}

/// One indexer's answer in the search stream.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerStreamEvent {
    pub indexer_id: i32,
    pub indexer_name: String,
    pub releases: Vec<FreeTextRelease>,
    /// Set when the indexer failed or was skipped.
    pub error: Option<IndexerSearchError>,
}

/// Final event of the search stream.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchDoneEvent {
    pub indexers: usize,
}

enum StreamEvent {
    Indexer(IndexerStreamEvent),
    Done(SearchDoneEvent),
}

type SseStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

fn push_match(
    matches: &mut Vec<LibraryMatch>,
    matched_ids: &mut Vec<(String, i32)>,
    candidate: &LibraryCandidate,
) {
    let key = (candidate.kind.to_owned(), candidate.id);
    if matched_ids.contains(&key) || matches.len() >= MAX_MATCHES {
        return;
    }
    matched_ids.push(key);
    matches.push(LibraryMatch {
        kind: candidate.kind.to_owned(),
        id: candidate.id,
        title: candidate.title.clone(),
        year: candidate.year,
    });
}

#[derive(Clone)]
struct LibraryCandidate {
    kind: &'static str,
    id: i32,
    title: String,
    original_title: Option<String>,
    year: i32,
    imdb_id: Option<String>,
    tmdb_id: Option<i32>,
}

async fn library_candidates(
    state: &AppState,
    caller: &crate::access::Caller,
) -> Result<Vec<LibraryCandidate>, Problem> {
    let allowed = allowed_root_folders(state, caller, Permission::SearchRun).await?;
    let allowed_root = |root_folder_id: i32| {
        allowed
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&root_folder_id))
    };
    let mut candidates = Vec::new();
    for movie in db::movies::list(&state.db).await.map_err(failed)? {
        if !allowed_root(movie.model.root_folder_id) {
            continue;
        }
        candidates.push(LibraryCandidate {
            kind: "movie",
            id: movie.model.id,
            title: movie.model.title,
            original_title: movie.model.original_title,
            year: movie.model.year,
            imdb_id: movie.model.imdb_id,
            tmdb_id: Some(movie.model.tmdb_id),
        });
    }
    for show in db::shows::list(&state.db).await.map_err(failed)? {
        if !allowed_root(show.root_folder_id) {
            continue;
        }
        candidates.push(LibraryCandidate {
            kind: "show",
            id: show.id,
            title: show.title,
            original_title: show.original_title,
            year: show.year,
            imdb_id: show.imdb_id,
            tmdb_id: show.tmdb_id,
        });
    }
    Ok(candidates)
}

fn normalize_imdb(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let digits = value.trim_start_matches('t');
    (!digits.is_empty()).then(|| format!("tt{digits}"))
}

fn id_matches(release: &IndexerRelease, candidate: &LibraryCandidate) -> bool {
    let imdb = release
        .imdb_id
        .as_deref()
        .and_then(normalize_imdb)
        .zip(candidate.imdb_id.as_deref().and_then(normalize_imdb))
        .is_some_and(|(a, b)| a == b);
    let tmdb = release
        .tmdb_id
        .zip(candidate.tmdb_id)
        .is_some_and(|(a, b)| a == b);
    imdb || tmdb
}

fn title_matches(candidate: &LibraryCandidate, title: &str, year: Option<i32>) -> bool {
    let parsed = normalize_release_title(title);
    if parsed.is_empty() {
        return false;
    }
    if let Some(year) = year
        && candidate.year != year
    {
        return false;
    }
    let candidate_title = normalize_release_title(&candidate.title);
    let original_title = candidate
        .original_title
        .as_deref()
        .map(normalize_release_title);
    parsed == candidate_title || original_title.as_deref() == Some(parsed.as_str())
}

fn library_matches(release: &IndexerRelease, candidates: &[LibraryCandidate]) -> Vec<LibraryMatch> {
    let mut matched_ids: Vec<(String, i32)> = Vec::new();
    let mut matches = Vec::new();
    for candidate in candidates {
        if id_matches(release, candidate) {
            push_match(&mut matches, &mut matched_ids, candidate);
        }
    }

    let movie_parsed = unseenarr_core::release::parse(&release.title);
    let tv_parsed = unseenarr_core::tv_release::parse(&release.title);
    let tv_numbered = !tv_parsed.seasons.is_empty()
        || !tv_parsed.episodes.is_empty()
        || !tv_parsed.absolute_episodes.is_empty()
        || tv_parsed.air_date.is_some();
    for candidate in candidates {
        if matches.len() >= MAX_MATCHES {
            break;
        }
        if candidate.kind == "movie" {
            if title_matches(
                candidate,
                &movie_parsed.title,
                movie_parsed.year.map(i32::from),
            ) {
                push_match(&mut matches, &mut matched_ids, candidate);
            }
        } else if tv_numbered
            && title_matches(candidate, &tv_parsed.title, tv_parsed.year.map(i32::from))
        {
            push_match(&mut matches, &mut matched_ids, candidate);
        }
    }
    matches
}

fn parse_ids(raw: Option<&str>, field: &str) -> Result<Vec<i32>, Problem> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let id: i32 = part
            .parse()
            .map_err(|_| Problem::validation(field, "must be comma-separated positive integers"))?;
        if id <= 0 {
            return Err(Problem::validation(
                field,
                "must be comma-separated positive integers",
            ));
        }
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

async fn interactive_indexers(state: &AppState) -> Result<Vec<db::indexers::Indexer>, Problem> {
    Ok(db::indexers::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|indexer| db::indexers::SearchKind::Interactive.allowed(&indexer.model))
        .collect())
}

/// Options for the free-text search form.
#[utoipa::path(
    get,
    path = "/api/v1/releases/search/options",
    tag = "releases",
    responses(
        (status = 200, description = "Interactive indexers and categories", body = FreeTextSearchOptions),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn search_options(
    _: Require<SearchRun>,
    State(state): State<AppState>,
) -> Result<Json<FreeTextSearchOptions>, Problem> {
    let indexers = interactive_indexers(&state)
        .await?
        .into_iter()
        .map(|indexer| SearchIndexer {
            id: indexer.model.id,
            name: indexer.model.name,
        })
        .collect();
    Ok(Json(FreeTextSearchOptions::new(indexers)))
}

/// Free-text search across indexers. Results arrive as server-sent events:
/// `indexer` once per indexer with its releases or error, then `done`.
#[utoipa::path(
    get,
    path = "/api/v1/releases/search",
    tag = "releases",
    params(FreeTextSearchParams),
    responses(
        (status = 200, description = "A server-sent event stream of indexer answers", content_type = "text/event-stream"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn search_releases(
    caller: Require<SearchRun>,
    State(state): State<AppState>,
    Query(params): Query<FreeTextSearchParams>,
) -> Result<Response, Problem> {
    let query = params.query.unwrap_or_default().trim().to_owned();
    if query.is_empty() {
        return Err(Problem::validation("query", "must not be empty"));
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(Problem::validation(
            "query",
            &format!("must be at most {MAX_QUERY_CHARS} characters"),
        ));
    }
    let categories = parse_ids(params.categories.as_deref(), "categories")?;
    let requested_indexers = parse_ids(params.indexer_ids.as_deref(), "indexerIds")?;

    let available = interactive_indexers(&state).await?;
    let selected: Vec<_> = if requested_indexers.is_empty() {
        available
    } else {
        let mut selected = Vec::with_capacity(requested_indexers.len());
        for id in &requested_indexers {
            let Some(indexer) = available.iter().find(|indexer| indexer.model.id == *id) else {
                return Err(Problem::validation(
                    "indexerIds",
                    "must name enabled indexers with interactive search on",
                ));
            };
            selected.push(indexer.clone());
        }
        selected
    };
    let candidates = library_candidates(&state, &caller).await?;
    let configured_minimum_seeders = crate::releases::minimum_seeders(&state).await;

    let proxy_ids: Vec<_> = selected
        .iter()
        .map(|indexer| indexer.model.proxy_id)
        .collect();
    let mut factory = IndexerFactory::new(&state, proxy_ids).await;
    let models: Vec<_> = selected.iter().map(|indexer| &indexer.model).collect();
    factory.prepare_definitions(&state, &models).await;
    let backoff_now = Utc::now();
    let total = selected.len();
    let (sender, receiver) = mpsc::unbounded_channel::<StreamEvent>();
    let mut join_set = JoinSet::new();

    for indexer in selected {
        let model = indexer.model;
        let initial_error = |error: IndexerSearchError| IndexerStreamEvent {
            indexer_id: error.indexer_id,
            indexer_name: error.indexer_name.clone(),
            releases: Vec::new(),
            error: Some(error),
        };
        if let Err(error) = IndexerFactory::check_kind(&model.kind) {
            let _ = sender.send(StreamEvent::Indexer(initial_error(
                IndexerSearchError::plain(model.id, model.name, error.message()),
            )));
            continue;
        }
        if let Some(message) = skipped_message(&model, backoff_now) {
            let _ = sender.send(StreamEvent::Indexer(initial_error(
                IndexerSearchError::backed_off(&model, message),
            )));
            continue;
        }
        let api_key = match decrypt(&state.secrets, &model.api_key) {
            Ok(key) => key,
            Err(_) => {
                let _ = sender.send(StreamEvent::Indexer(initial_error(
                    IndexerSearchError::plain(
                        model.id,
                        model.name,
                        "The stored API key cannot be read; enter it again".to_owned(),
                    ),
                )));
                continue;
            }
        };
        let client = match factory.build(&state, &model, api_key.expose()) {
            Ok(client) => client,
            Err(error) => {
                let _ = sender.send(StreamEvent::Indexer(initial_error(
                    IndexerSearchError::plain(model.id, model.name, error.message()),
                )));
                continue;
            }
        };
        if let Some(limit) = crate::indexer_limits::reserve_query(&state, &model) {
            let _ = sender.send(StreamEvent::Indexer(initial_error(
                IndexerSearchError::limit_reached(&model, limit),
            )));
            continue;
        }
        let indexer_minimum_seeders = model
            .minimum_seeders
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(configured_minimum_seeders);
        let indexer_id = model.id;
        let indexer_name = model.name;
        let client = crate::indexer_history::recorded_client(
            state.indexer_history.clone(),
            client,
            indexer_id,
            indexer_name.clone(),
            db::indexer_history::Source::Interactive,
        );
        let indexer_url = model.url;
        let indexer_kind = model.kind;
        let stored_key = model.api_key;
        let caps_cache = state.indexer_caps.clone();
        let state_clone = state.clone();
        let query = query.clone();
        let categories = categories.clone();
        let candidates = candidates.clone();
        let tx = sender.clone();
        join_set.spawn(async move {
            let result = async {
                let caps = caps_cache
                    .caps(
                        indexer_id,
                        &indexer_url,
                        &indexer_kind,
                        &stored_key,
                        client.as_ref(),
                    )
                    .await?;
                client.search_text(&caps, &query, &categories).await
            }
            .await;
            let event = match result {
                Ok(found) => {
                    record_success(&state_clone, indexer_id).await;
                    let now = Utc::now();
                    let mut releases = Vec::with_capacity(found.len());
                    let mut cache_entries = Vec::with_capacity(found.len());
                    for release in found {
                        if cache_entries.len() >= MAX_RELEASES_PER_INDEXER {
                            break;
                        }
                        let too_few_seeders = indexer_minimum_seeders > 0
                            && release.protocol == Protocol::Torrent
                            && release
                                .seeders
                                .is_some_and(|seeders| seeders < indexer_minimum_seeders);
                        if too_few_seeders {
                            continue;
                        }
                        let id = hex(&rand::random::<[u8; 16]>());
                        let matches = library_matches(&release, &candidates);
                        cache_entries.push((
                            id.clone(),
                            CachedRelease {
                                target: CachedTarget::Standalone,
                                indexer_id,
                                indexer_name: indexer_name.clone(),
                                guid: release.guid.clone(),
                                title: release.title.clone(),
                                indexer_flags: release.indexer_flags.clone(),
                                minimum_ratio: release.minimum_ratio,
                                minimum_seed_time_seconds: release.minimum_seed_time_seconds,
                                download_url: release.download_url.clone(),
                                magnet_url: release.magnet_url.clone(),
                                info_hash: release.info_hash.clone(),
                                size: release.size,
                                quality_id: 0,
                                custom_format_score: 0,
                                protocol: release.protocol.as_str().to_owned(),
                                accepted: true,
                                group: Vec::new(),
                            },
                        ));
                        releases.push(FreeTextRelease::from_indexer(
                            &release,
                            indexer_id,
                            &indexer_name,
                            id,
                            now,
                            matches,
                        ));
                    }
                    state_clone.search_cache.insert_batch(cache_entries);
                    IndexerStreamEvent {
                        indexer_id,
                        indexer_name,
                        releases,
                        error: None,
                    }
                }
                Err(error) => {
                    let failure = IndexerFailure::from_indexer(&error);
                    tracing::warn!(
                        indexer_id,
                        indexer = %indexer_name,
                        error = %failure.message,
                        "indexer text search failed"
                    );
                    let recorded = record_failure(&state_clone, indexer_id, &failure).await;
                    let mut problem = IndexerSearchError::plain(
                        indexer_id,
                        indexer_name.clone(),
                        failure.message,
                    );
                    if let Some((failures, until)) = recorded {
                        problem.consecutive_failures = Some(failures);
                        problem.backoff_until = until;
                    }
                    IndexerStreamEvent {
                        indexer_id,
                        indexer_name,
                        releases: Vec::new(),
                        error: Some(problem),
                    }
                }
            };
            let _ = tx.send(StreamEvent::Indexer(event));
        });
    }

    let done_sender = sender;
    tokio::spawn(async move {
        while join_set.join_next().await.is_some() {}
        let _ = done_sender.send(StreamEvent::Done(SearchDoneEvent { indexers: total }));
    });

    let stream = stream::unfold(receiver, |mut receiver| async move {
        let event = receiver.recv().await?;
        let sse = match event {
            StreamEvent::Indexer(event) => Event::default()
                .event("indexer")
                .data(serde_json::to_string(&event).unwrap_or_default()),
            StreamEvent::Done(done) => Event::default()
                .event("done")
                .data(serde_json::to_string(&done).unwrap_or_default()),
        };
        Some((Ok::<_, Infallible>(sse), receiver))
    });
    Ok(Sse::new(Box::pin(stream) as SseStream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unseenarr_core::scoring::Protocol;

    fn candidate(kind: &'static str, title: &str, year: i32) -> LibraryCandidate {
        LibraryCandidate {
            kind,
            id: 1,
            title: title.to_owned(),
            original_title: None,
            year,
            imdb_id: Some("tt0133093".to_owned()),
            tmdb_id: Some(603),
        }
    }

    fn release(title: &str) -> IndexerRelease {
        IndexerRelease {
            protocol: Protocol::Torrent,
            title: title.to_owned(),
            guid: "g".to_owned(),
            size: None,
            download_url: None,
            magnet_url: None,
            info_hash: None,
            seeders: None,
            peers: None,
            published: None,
            usenet_date: None,
            categories: Vec::new(),
            grabs: None,
            imdb_id: None,
            tmdb_id: None,
            files: None,
            poster: None,
            group: None,
            password_protected: None,
            indexer_flags: Vec::new(),
            minimum_ratio: None,
            minimum_seed_time_seconds: None,
        }
    }

    #[test]
    fn matches_by_title_and_year_and_by_id() {
        let candidates = vec![candidate("movie", "The Matrix", 1999)];
        let by_title = library_matches(
            &release("The.Matrix.1999.1080p.BluRay.x264-ALPHA"),
            &candidates,
        );
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_title[0].kind, "movie");
        let mut with_id = release("Something.2020.1080p.WEB-DL");
        with_id.imdb_id = Some("tt0133093".to_owned());
        assert_eq!(library_matches(&with_id, &candidates).len(), 1);
        assert!(library_matches(&release("The.Matrix.2001.1080p.BluRay"), &candidates).is_empty());
    }

    #[test]
    fn parses_comma_separated_ids_and_rejects_bad_values() {
        assert_eq!(
            parse_ids(Some("2000, 5000,,2000"), "categories").unwrap(),
            vec![2000, 5000]
        );
        assert!(parse_ids(Some("abc"), "categories").is_err());
        assert!(parse_ids(Some("0"), "categories").is_err());
    }
}
