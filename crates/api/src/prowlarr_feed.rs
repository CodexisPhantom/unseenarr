//! Prowlarr-compatible Torznab and Newznab feeds (issue #731,
//! docs/14-compatibility.md). Each saved indexer is served at
//! `/prowlarr/{id}/api` and its release files at `/prowlarr/{id}/download`
//! through signed links.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use db::indexer_history::Source;
use db::secret::{Secret, decrypt, encrypt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unseenarr_core::indexer::{
    Caps, Category, DownloadedRelease, FeedMode, Indexer, IndexerError, IndexerRelease, MovieQuery,
    PageRequest, TvQuery,
};
use unseenarr_core::permission::Permission;
use unseenarr_core::scoring::Protocol;

use crate::AppState;
use crate::access::{ApiKeyRejection, caller_from_api_key, presented_api_key};
use crate::indexer_backoff::{IndexerFailure, record_failure, record_success, skipped_message};
use crate::indexer_factory::{BuildError, IndexerFactory};
use crate::indexer_history::{record_grab, recorded_client};
use crate::indexer_limits;

/// How long a signed download link stays valid.
pub(crate) const LINK_TTL: Duration = Duration::from_secs(15 * 60);

const XML_DECLARATION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>"#;

/// Every route of the per-indexer feeds.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/prowlarr/{id}/api", get(feed))
        .route("/prowlarr/{id}/download", get(download))
}

#[derive(Debug)]
struct FeedError {
    status: StatusCode,
    code: u32,
    description: String,
    retry_after: Option<u64>,
}

impl FeedError {
    fn new(status: StatusCode, code: u32, description: impl Into<String>) -> Self {
        Self {
            status,
            code,
            description: description.into(),
            retry_after: None,
        }
    }

    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, 100, "Incorrect user credentials")
    }

    fn forbidden(permission: Permission) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            102,
            format!("Insufficient privileges: missing permission `{permission}`"),
        )
    }

    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, 202, "Indexer Not Found")
    }

    fn bad_request(code: u32, description: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, description)
    }

    fn conflict(description: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, 500, description)
    }

    fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            500,
            "Internal server error",
        )
    }

    fn too_many(description: impl Into<String>, retry_after: u64) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: 429,
            description: description.into(),
            retry_after: Some(retry_after.max(1)),
        }
    }
}

impl IntoResponse for FeedError {
    fn into_response(self) -> Response {
        let body = error_xml(self.code, &self.description);
        let mut builder = Response::builder()
            .status(self.status)
            .header(header::CONTENT_TYPE, "application/xml; charset=utf-8");
        if let Some(seconds) = self.retry_after {
            builder = builder.header(header::RETRY_AFTER, seconds.to_string());
        }
        builder
            .body(Body::from(body))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    }
}

pub(crate) struct QueryParams {
    pairs: Vec<(String, String)>,
}

impl QueryParams {
    pub(crate) fn parse(uri: &Uri) -> Self {
        let pairs = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        Self { pairs }
    }

    pub(crate) fn first(&self, name: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn non_empty(&self, name: &str) -> Option<&str> {
        self.first(name)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    /// Every non-empty value of a repeated query parameter, trimmed.
    pub(crate) fn all_non_empty(&self, name: &str) -> Vec<&str> {
        self.pairs
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
            .collect()
    }
}

enum FeedRequest {
    Caps,
    Movie(MovieQuery),
    Tv(TvQuery),
    Text {
        query: String,
        categories: Vec<i32>,
        required_mode: Option<FeedMode>,
    },
    Latest {
        categories: Vec<i32>,
        mode: FeedMode,
    },
}

fn parse_id(raw: &str) -> Result<i32, FeedError> {
    raw.trim()
        .parse::<i32>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(FeedError::not_found)
}

struct Auth {
    key: String,
    key_id: i32,
}

async fn authenticate(
    state: &AppState,
    parts: &Parts,
    permission: Permission,
) -> Result<Auth, FeedError> {
    let Some(key) = presented_api_key(parts) else {
        return Err(FeedError::unauthorized());
    };
    if key.trim().is_empty() {
        return Err(FeedError::unauthorized());
    }
    let caller = caller_from_api_key(state, &key)
        .await
        .map_err(|rejection| match rejection {
            ApiKeyRejection::Unauthorized => FeedError::unauthorized(),
            ApiKeyRejection::Internal => FeedError::internal(),
        })?;
    if !caller.has(permission) {
        return Err(FeedError::forbidden(permission));
    }
    let key_id = caller.api_key().ok_or_else(FeedError::unauthorized)?;
    Ok(Auth { key, key_id })
}

async fn load_indexer(state: &AppState, id: i32) -> Result<db::indexers::Indexer, FeedError> {
    let indexer = db::indexers::find(&state.db, id)
        .await
        .map_err(|error| {
            tracing::error!(%error, "prowlarr feed indexer lookup");
            FeedError::internal()
        })?
        .ok_or_else(FeedError::not_found)?;
    if !indexer.model.enabled {
        return Err(FeedError::new(StatusCode::GONE, 410, "Indexer is disabled"));
    }
    Ok(indexer)
}

pub(crate) fn app_source(headers: &HeaderMap) -> Source {
    let from_user_agent = || {
        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .unwrap_or_default();
        if user_agent.is_empty() || user_agent.starts_with("Mozilla/5.0") {
            return Source::Other;
        }
        let name: String = user_agent
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric())
            .collect();
        if name.is_empty() {
            Source::Other
        } else {
            Source::for_app(Some(&name))
        }
    };
    let Some(value) = headers
        .get("x-prowlarr-client")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return from_user_agent();
    };
    match value {
        "0" => from_user_agent(),
        "1" => {
            let source = from_user_agent();
            if source == Source::Other {
                Source::Prowlarr
            } else {
                source
            }
        }
        _ => Source::for_app(Some(value)),
    }
}

pub(crate) fn valid_host(host: &str) -> bool {
    if host.is_empty()
        || host.bytes().any(|byte| {
            byte.is_ascii_whitespace() || matches!(byte, b'/' | b'\\' | b'@' | b'?' | b'#')
        })
    {
        return false;
    }
    let Ok(url) = url::Url::parse(&format!("http://{host}")) else {
        return false;
    };
    url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.host_str().is_some()
}

pub(crate) fn peer_address_is_trusted(
    peer: Option<std::net::IpAddr>,
    trusted: &[ipnet::IpNet],
) -> bool {
    let Some(peer) = peer else {
        return false;
    };
    let peer = match peer {
        std::net::IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map_or(std::net::IpAddr::V6(ip), std::net::IpAddr::V4),
        peer => peer,
    };
    trusted.iter().any(|net| net.contains(&peer))
}

/// The public base URL derived from the request headers, URI and whether the
/// peer is a trusted proxy. `X-Forwarded-Proto` is trusted only for a
/// `UNSEENARR_TRUSTED_PROXIES` peer.
pub(crate) fn base_url_from_parts(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    trusted_peer: bool,
) -> String {
    let origin = match &state.base_origin {
        Some(origin) => origin.clone(),
        None => {
            let scheme = if trusted_peer {
                headers
                    .get("x-forwarded-proto")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split(',').next())
                    .map(str::trim)
                    .filter(|value| matches!(*value, "http" | "https"))
                    .unwrap_or("http")
            } else {
                "http"
            };
            let host = headers
                .get(header::HOST)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| valid_host(value))
                .or_else(|| {
                    uri.authority()
                        .map(|authority| authority.as_str())
                        .filter(|value| valid_host(value))
                })
                .unwrap_or("localhost");
            format!("{scheme}://{host}")
        }
    };
    format!("{origin}{}", state.base_path)
}

pub(crate) fn base_url(state: &AppState, parts: &Parts) -> String {
    let trusted = crate::audit::peer_is_trusted(parts, &state.trusted_proxies);
    base_url_from_parts(state, &parts.headers, &parts.uri, trusted)
}

fn parse_imdb_id(query: &QueryParams) -> Result<Option<String>, FeedError> {
    let Some(raw) = query.non_empty("imdbid") else {
        return Ok(None);
    };
    let digits = raw
        .strip_prefix("tt")
        .or_else(|| raw.strip_prefix("TT"))
        .unwrap_or(raw);
    let number = digits
        .parse::<u32>()
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(|| FeedError::bad_request(201, "Incorrect parameter (imdbid)"))?;
    Ok(Some(format!("{number:07}")))
}

fn parse_i32_param(
    query: &QueryParams,
    name: &str,
    positive: bool,
) -> Result<Option<i32>, FeedError> {
    let Some(raw) = query.non_empty(name) else {
        return Ok(None);
    };
    let value = raw
        .parse::<i32>()
        .map_err(|_| FeedError::bad_request(201, format!("Incorrect parameter ({name})")))?;
    if positive && value <= 0 {
        return Err(FeedError::bad_request(
            201,
            format!("Incorrect parameter ({name})"),
        ));
    }
    Ok(Some(value))
}

fn parse_u16_param(query: &QueryParams, name: &str) -> Result<Option<u16>, FeedError> {
    let Some(raw) = query.non_empty(name) else {
        return Ok(None);
    };
    raw.parse::<u16>()
        .map(Some)
        .map_err(|_| FeedError::bad_request(201, format!("Incorrect parameter ({name})")))
}

fn parse_u32_param(query: &QueryParams, name: &str) -> Result<Option<u32>, FeedError> {
    let Some(raw) = query.non_empty(name) else {
        return Ok(None);
    };
    raw.parse::<u32>()
        .map(Some)
        .map_err(|_| FeedError::bad_request(201, format!("Incorrect parameter ({name})")))
}

fn parse_categories(query: &QueryParams) -> Result<Option<Vec<i32>>, FeedError> {
    let Some(raw) = query.non_empty("cat") else {
        return Ok(None);
    };
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let id = part
            .parse::<i32>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| FeedError::bad_request(201, "Incorrect parameter (cat)"))?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok((!ids.is_empty()).then_some(ids))
}

fn stored_categories(
    model: &db::entities::indexers::Model,
    tv: bool,
) -> Result<Vec<i32>, FeedError> {
    let value = if tv
        && model
            .tv_categories
            .as_array()
            .is_some_and(|items| !items.is_empty())
    {
        &model.tv_categories
    } else {
        &model.categories
    };
    serde_json::from_value(value.clone()).map_err(|_| {
        FeedError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            500,
            "The stored categories could not be read",
        )
    })
}

fn categories_for(
    query: &QueryParams,
    model: &db::entities::indexers::Model,
    tv: bool,
) -> Result<Vec<i32>, FeedError> {
    match parse_categories(query)? {
        Some(categories) => Ok(categories),
        None => stored_categories(model, tv),
    }
}

fn non_empty_joined(query: &QueryParams, names: &[&str]) -> Option<String> {
    let mut parts = Vec::new();
    for name in names {
        if let Some(value) = query.non_empty(name) {
            parts.push(value);
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn parse_request(
    query: &QueryParams,
    t_raw: &str,
    model: &db::entities::indexers::Model,
) -> Result<FeedRequest, FeedError> {
    let t = t_raw.to_ascii_lowercase();
    match t.as_str() {
        "caps" => Ok(FeedRequest::Caps),
        "movie" => {
            let imdb_id = parse_imdb_id(query)?;
            let tmdb_id = parse_i32_param(query, "tmdbid", true)?;
            let year = parse_i32_param(query, "year", false)?;
            let title = query.non_empty("q").unwrap_or_default().to_owned();
            let categories = categories_for(query, model, false)?;
            if imdb_id.is_none() && tmdb_id.is_none() && title.is_empty() {
                Ok(FeedRequest::Latest {
                    categories,
                    mode: FeedMode::Movie,
                })
            } else {
                Ok(FeedRequest::Movie(MovieQuery {
                    tmdb_id,
                    imdb_id,
                    title,
                    year,
                    categories,
                }))
            }
        }
        "tvsearch" => {
            for name in ["tvmazeid", "rid", "traktid", "vid"] {
                if query.non_empty(name).is_some() {
                    return Err(FeedError::bad_request(
                        201,
                        format!("Incorrect parameter ({name})"),
                    ));
                }
            }
            let imdb_id = parse_imdb_id(query)?;
            let tvdb_id = parse_i32_param(query, "tvdbid", true)?;
            let tmdb_id = parse_i32_param(query, "tmdbid", true)?;
            let season = parse_u16_param(query, "season")?;
            let episode = parse_u16_param(query, "ep")?;
            let title = query.non_empty("q").unwrap_or_default().to_owned();
            let categories = categories_for(query, model, true)?;
            let has_search =
                imdb_id.is_some() || tvdb_id.is_some() || tmdb_id.is_some() || !title.is_empty();
            if !has_search && (season.is_some() || episode.is_some()) {
                return Err(FeedError::bad_request(201, "Incorrect parameter (q or id)"));
            }
            if !has_search {
                Ok(FeedRequest::Latest {
                    categories,
                    mode: FeedMode::Tv,
                })
            } else {
                Ok(FeedRequest::Tv(TvQuery {
                    tvdb_id,
                    tmdb_id,
                    imdb_id,
                    title,
                    season,
                    episode,
                    categories,
                }))
            }
        }
        "search" => {
            let categories = categories_for(query, model, false)?;
            match query.non_empty("q") {
                Some(query) => Ok(FeedRequest::Text {
                    query: query.to_owned(),
                    categories,
                    required_mode: None,
                }),
                None => Ok(FeedRequest::Latest {
                    categories,
                    mode: FeedMode::Search,
                }),
            }
        }
        "music" => {
            let categories = categories_for(query, model, false)?;
            let query = non_empty_joined(
                query,
                &["q", "artist", "album", "track", "label", "year", "genre"],
            );
            match query {
                Some(query) => Ok(FeedRequest::Text {
                    query,
                    categories,
                    required_mode: Some(FeedMode::Music),
                }),
                None => Ok(FeedRequest::Latest {
                    categories,
                    mode: FeedMode::Music,
                }),
            }
        }
        "book" => {
            let categories = categories_for(query, model, false)?;
            let query = non_empty_joined(
                query,
                &["q", "title", "author", "publisher", "year", "genre"],
            );
            match query {
                Some(query) => Ok(FeedRequest::Text {
                    query,
                    categories,
                    required_mode: Some(FeedMode::Book),
                }),
                None => Ok(FeedRequest::Latest {
                    categories,
                    mode: FeedMode::Book,
                }),
            }
        }
        _ => Err(FeedError::bad_request(
            202,
            format!("No such function ({t_raw})"),
        )),
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn seconds_until(until: DateTime<Utc>, now: DateTime<Utc>) -> u64 {
    let remaining = until.signed_duration_since(now);
    let mut seconds = u64::try_from(remaining.num_seconds().max(0)).unwrap_or(0);
    if remaining.subsec_nanos() > 0 {
        seconds = seconds.saturating_add(1);
    }
    seconds.max(1)
}

fn seconds_until_text(text: &str) -> Option<u64> {
    let until = DateTime::parse_from_rfc3339(text).ok()?;
    Some(seconds_until(until.with_timezone(&Utc), Utc::now()))
}

fn duration_seconds(value: Duration) -> u64 {
    let mut seconds = value.as_secs();
    if value.subsec_nanos() > 0 {
        seconds = seconds.saturating_add(1);
    }
    seconds.max(1)
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Ticket {
    pub(crate) indexer_id: i32,
    pub(crate) key_id: i32,
    pub(crate) target: String,
    pub(crate) file: String,
    pub(crate) expires_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketError {
    Invalid,
    Expired,
}

fn seal_ticket(state: &AppState, ticket: &Ticket) -> Result<String, FeedError> {
    let payload = serde_json::to_string(ticket).map_err(|_| FeedError::internal())?;
    let encrypted = encrypt(&state.secrets, &Secret::new(payload));
    Ok(URL_SAFE_NO_PAD.encode(encrypted.as_bytes()))
}

fn open_ticket(state: &AppState, token: &str, now: u64) -> Result<Ticket, TicketError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| TicketError::Invalid)?;
    let encrypted = std::str::from_utf8(&bytes).map_err(|_| TicketError::Invalid)?;
    let secret = decrypt(&state.secrets, encrypted).map_err(|_| TicketError::Invalid)?;
    let ticket: Ticket = serde_json::from_str(secret.expose()).map_err(|_| TicketError::Invalid)?;
    if ticket.indexer_id <= 0
        || ticket.key_id <= 0
        || ticket.target.trim().is_empty()
        || ticket.file.trim().is_empty()
    {
        return Err(TicketError::Invalid);
    }
    if ticket.expires_at_ms <= now {
        return Err(TicketError::Expired);
    }
    Ok(ticket)
}

fn signed_download_url(
    state: &AppState,
    base: &str,
    api_key: &str,
    ticket: &Ticket,
) -> Result<String, FeedError> {
    let token = seal_ticket(state, ticket)?;
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("apikey", api_key)
        .append_pair("link", &token)
        .append_pair("file", &ticket.file)
        .finish();
    Ok(format!(
        "{base}/prowlarr/{}/download?{query}",
        ticket.indexer_id
    ))
}

/// A signed download link for the search API. Returns `None` when the ticket
/// cannot be sealed.
pub(crate) fn proxy_download_link(
    state: &AppState,
    base: &str,
    api_key: &str,
    ticket: &Ticket,
) -> Option<String> {
    signed_download_url(state, base, api_key, ticket).ok()
}

fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            ch if (ch as u32) < 0x20 && !matches!(ch, '\t' | '\n' | '\r') => {}
            ch => escaped.push(ch),
        }
    }
    escaped
}

fn error_xml(code: u32, description: &str) -> String {
    format!(
        "{XML_DECLARATION}\n<error code=\"{code}\" description=\"{}\" />",
        xml_escape(description)
    )
}

fn xml_response(status: StatusCode, content_type: &'static str, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

struct CategoryNode {
    id: u32,
    name: String,
    children: Vec<(u32, String)>,
}

fn is_parent_category(id: u32) -> bool {
    matches!(id, 1000 | 2000 | 3000 | 4000 | 5000 | 6000 | 7000 | 8000) || id >= 100_000
}

fn standard_parent_name(id: u32) -> String {
    definitions::categories::standard_category_by_id(id)
        .map(|category| category.name.to_owned())
        .unwrap_or_else(|| format!("Category {id}"))
}

fn category_tree(categories: &[Category]) -> Vec<CategoryNode> {
    let mut nodes: BTreeMap<u32, CategoryNode> = BTreeMap::new();
    for category in categories {
        if category.id == 0 {
            continue;
        }
        if is_parent_category(category.id) {
            let node = nodes.entry(category.id).or_insert_with(|| CategoryNode {
                id: category.id,
                name: category.name.clone(),
                children: Vec::new(),
            });
            node.name = category.name.clone();
        } else {
            let parent_id = (category.id / 1000) * 1000;
            let parent_id = if is_parent_category(parent_id) {
                parent_id
            } else {
                category.id
            };
            if parent_id == category.id {
                nodes.entry(category.id).or_insert_with(|| CategoryNode {
                    id: category.id,
                    name: category.name.clone(),
                    children: Vec::new(),
                });
                continue;
            }
            let node = nodes.entry(parent_id).or_insert_with(|| CategoryNode {
                id: parent_id,
                name: standard_parent_name(parent_id),
                children: Vec::new(),
            });
            if !node.children.iter().any(|(id, _)| *id == category.id) {
                node.children.push((category.id, category.name.clone()));
            }
        }
    }
    let mut tree: Vec<CategoryNode> = nodes.into_values().collect();
    for node in &mut tree {
        node.children.sort_by_key(|(id, _)| *id);
    }
    tree.sort_by(
        |left, right| match (left.id >= 100_000, right.id >= 100_000) {
            (false, false) => left.id.cmp(&right.id),
            (true, true) => left.name.cmp(&right.name),
            (left_custom, _) => left_custom.cmp(&false),
        },
    );
    tree
}

fn mode_xml(element: &str, mode: Option<&unseenarr_core::indexer::SearchMode>) -> String {
    match mode {
        Some(mode) => format!(
            "    <{element} available=\"yes\" supportedParams=\"{}\" />\n",
            xml_escape(&mode.params.join(","))
        ),
        None => format!("    <{element} available=\"no\" supportedParams=\"\" />\n"),
    }
}

fn render_caps(caps: &Caps) -> String {
    let max = caps.limits_max.filter(|limit| *limit > 0).unwrap_or(100);
    let default = caps
        .limits_default
        .filter(|limit| *limit > 0)
        .map(|limit| limit.min(max))
        .unwrap_or_else(|| max.min(100));
    let retention = caps.retention_days.unwrap_or(0);
    let mut body = format!(
        "{XML_DECLARATION}\n<caps>\n  <server version=\"1.1\" title=\"Unseenarr\" strapline=\"Unseenarr indexer feed\" email=\"\" url=\"\" image=\"\" />\n  <limits max=\"{max}\" default=\"{default}\" />\n  <retention days=\"{retention}\" />\n  <registration available=\"no\" open=\"no\" />\n  <searching>\n"
    );
    body.push_str(&mode_xml("search", caps.search.as_ref()));
    body.push_str(&mode_xml("tv-search", caps.tv_search.as_ref()));
    body.push_str(&mode_xml("movie-search", caps.movie_search.as_ref()));
    body.push_str(&mode_xml("music-search", caps.music_search.as_ref()));
    body.push_str(&mode_xml("audio-search", caps.music_search.as_ref()));
    body.push_str(&mode_xml("book-search", caps.book_search.as_ref()));
    body.push_str("  </searching>\n  <categories>\n");
    for node in category_tree(&caps.categories) {
        if node.children.is_empty() {
            body.push_str(&format!(
                "    <category id=\"{}\" name=\"{}\" />\n",
                node.id,
                xml_escape(&node.name)
            ));
        } else {
            body.push_str(&format!(
                "    <category id=\"{}\" name=\"{}\">\n",
                node.id,
                xml_escape(&node.name)
            ));
            for (id, name) in node.children {
                body.push_str(&format!(
                    "      <subcat id=\"{id}\" name=\"{}\" />\n",
                    xml_escape(&name)
                ));
            }
            body.push_str("    </category>\n");
        }
    }
    body.push_str("  </categories>\n</caps>\n");
    body
}

fn flag_attrs(release: &IndexerRelease, protocol: Protocol) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    for flag in &release.indexer_flags {
        match *flag {
            1 => attrs.push(("downloadvolumefactor".to_owned(), "0".to_owned())),
            2 => attrs.push(("downloadvolumefactor".to_owned(), "0.5".to_owned())),
            256 => attrs.push(("downloadvolumefactor".to_owned(), "0.25".to_owned())),
            512 => attrs.push(("downloadvolumefactor".to_owned(), "0.75".to_owned())),
            4 => attrs.push(("uploadvolumefactor".to_owned(), "2".to_owned())),
            32 => attrs.push(("tag".to_owned(), "internal".to_owned())),
            128 => attrs.push(("tag".to_owned(), "scene".to_owned())),
            2048 if protocol == Protocol::Usenet => {
                attrs.push(("nuked".to_owned(), "1".to_owned()));
            }
            _ => {}
        }
    }
    attrs
}

fn imdb_digits(imdb_id: &str) -> &str {
    let trimmed = imdb_id.trim();
    trimmed
        .strip_prefix("tt")
        .or_else(|| trimmed.strip_prefix("TT"))
        .unwrap_or(trimmed)
}

pub(crate) fn feed_guid(indexer_id: i32, release: &IndexerRelease) -> String {
    let mut hasher = Sha256::new();
    hasher.update(indexer_id.to_le_bytes());
    hasher.update([0]);
    hasher.update(release.guid.as_bytes());
    crate::auth::hex(&hasher.finalize())
}

struct LinkContext<'a> {
    base: &'a str,
    api_key: &'a str,
    key_id: i32,
    expires_at_ms: u64,
}

fn render_feed(
    state: &AppState,
    model: &db::entities::indexers::Model,
    protocol: Protocol,
    releases: &[IndexerRelease],
    links: &LinkContext<'_>,
) -> Result<String, FeedError> {
    let (torrent, attr_prefix) = match protocol {
        Protocol::Torrent => (true, "torznab"),
        Protocol::Usenet => (false, "newznab"),
    };
    let namespace = if torrent {
        r#"xmlns:atom="http://www.w3.org/2005/Atom" xmlns:torznab="http://torznab.com/schemas/2015/feed""#
    } else {
        r#"xmlns:atom="http://www.w3.org/2005/Atom" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/""#
    };
    let self_link = format!("{}/prowlarr/{}/api", links.base, model.id);
    let mut xml = format!(
        "{XML_DECLARATION}\n<rss version=\"1.0\" {namespace}>\n  <channel>\n    <atom:link href=\"{}\" rel=\"self\" type=\"application/rss+xml\" />\n    <title>{}</title>\n    <description>{}</description>\n    <language>en-US</language>\n    <category>search</category>\n",
        xml_escape(&self_link),
        xml_escape(&model.name),
        xml_escape(&model.name)
    );
    for release in releases {
        let target = release
            .download_url
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .or_else(|| {
                release
                    .magnet_url
                    .as_deref()
                    .filter(|url| !url.trim().is_empty())
            });
        let Some(target) = target else {
            continue;
        };
        let file = if release.title.trim().is_empty() {
            "release".to_owned()
        } else {
            release.title.trim().to_owned()
        };
        let ticket = Ticket {
            indexer_id: model.id,
            key_id: links.key_id,
            target: target.to_owned(),
            file: file.clone(),
            expires_at_ms: links.expires_at_ms,
        };
        let link = signed_download_url(state, links.base, links.api_key, &ticket)?;
        let guid = feed_guid(model.id, release);
        let published = release
            .posted_at()
            .unwrap_or_else(Utc::now)
            .format("%a, %d %b %Y %H:%M:%S %z");
        let mime = if torrent {
            "application/x-bittorrent"
        } else {
            "application/x-nzb"
        };
        let title = xml_escape(&release.title);
        let link_xml = xml_escape(&link);
        xml.push_str("    <item>\n");
        xml.push_str(&format!("      <title>{title}</title>\n"));
        xml.push_str(&format!(
            "      <guid isPermaLink=\"false\">{guid}</guid>\n"
        ));
        xml.push_str(&format!(
            "      <prowlarrindexer id=\"{}\">{}</prowlarrindexer>\n",
            model.id,
            xml_escape(&model.name)
        ));
        xml.push_str(&format!("      <description>{title}</description>\n"));
        xml.push_str(&format!("      <link>{link_xml}</link>\n"));
        xml.push_str(&format!("      <pubDate>{published}</pubDate>\n"));
        if let Some(size) = release.size {
            xml.push_str(&format!("      <size>{size}</size>\n"));
            xml.push_str(&format!(
                "      <enclosure url=\"{link_xml}\" length=\"{size}\" type=\"{mime}\" />\n"
            ));
        } else {
            xml.push_str(&format!(
                "      <enclosure url=\"{link_xml}\" type=\"{mime}\" />\n"
            ));
        }
        let mut attrs: Vec<(String, String)> = Vec::new();
        for category in &release.categories {
            attrs.push(("category".to_owned(), category.to_string()));
        }
        if let Some(size) = release.size {
            attrs.push(("size".to_owned(), size.to_string()));
        }
        if torrent {
            if let Some(seeders) = release.seeders {
                attrs.push(("seeders".to_owned(), seeders.to_string()));
            }
            if let Some(peers) = release.peers {
                attrs.push(("peers".to_owned(), peers.to_string()));
            }
        }
        if let Some(hash) = &release.info_hash {
            attrs.push(("infohash".to_owned(), hash.to_ascii_lowercase()));
        }
        if let Some(imdb) = &release.imdb_id {
            attrs.push(("imdb".to_owned(), imdb_digits(imdb).to_owned()));
        }
        if let Some(tmdb) = release.tmdb_id.filter(|id| *id > 0) {
            attrs.push(("tmdbid".to_owned(), tmdb.to_string()));
        }
        if let Some(grabs) = release.grabs {
            attrs.push(("grabs".to_owned(), grabs.to_string()));
        }
        if let Some(files) = release.files {
            attrs.push(("files".to_owned(), files.to_string()));
        }
        if let Some(group) = &release.group {
            attrs.push(("group".to_owned(), group.clone()));
        }
        if let Some(password) = release.password_protected {
            attrs.push((
                "password".to_owned(),
                if password { "1" } else { "0" }.to_owned(),
            ));
        }
        attrs.extend(flag_attrs(release, protocol));
        for (name, value) in attrs {
            xml.push_str(&format!(
                "      <{attr_prefix}:attr name=\"{}\" value=\"{}\" />\n",
                xml_escape(&name),
                xml_escape(&value)
            ));
        }
        xml.push_str("    </item>\n");
    }
    xml.push_str("  </channel>\n</rss>\n");
    Ok(xml)
}

pub(crate) fn scrub_upstream_text(
    model: &db::entities::indexers::Model,
    api_key: &str,
    text: &str,
) -> String {
    let scrubbed = unseenarr_core::indexer::scrub_download_text(text, &model.url, api_key);
    redact_urls(&scrubbed)
}

fn find_url_start(text: &str) -> Option<usize> {
    match (text.find("http://"), text.find("https://")) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(index), None) | (None, Some(index)) => Some(index),
        (None, None) => None,
    }
}

fn redact_urls(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_url_start(rest) {
        output.push_str(&rest[..start]);
        let candidate = &rest[start..];
        let end = candidate
            .find(|ch: char| {
                ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | ')' | ']' | ',' | ';')
            })
            .unwrap_or(candidate.len());
        output.push_str("[redacted]");
        rest = &candidate[end..];
    }
    output.push_str(rest);
    output
}

pub(crate) fn is_local_indexer_error(error: &IndexerError) -> bool {
    matches!(error, IndexerError::Url(_) | IndexerError::Unsupported(_))
}

pub(crate) fn mode_available(caps: &Caps, mode: FeedMode) -> bool {
    match mode {
        FeedMode::Auto => true,
        FeedMode::Movie => caps.movie_search.is_some(),
        FeedMode::Tv => caps.tv_search.is_some(),
        FeedMode::Music => caps.music_search.is_some(),
        FeedMode::Book => caps.book_search.is_some(),
        FeedMode::Search => caps.search.is_some(),
    }
}

async fn feed_indexer_error(
    state: &AppState,
    model: &db::entities::indexers::Model,
    error: IndexerError,
) -> FeedError {
    let failure = IndexerFailure::from_indexer(&error);
    let api_key = decrypt(&state.secrets, &model.api_key)
        .map(|secret| secret.expose().to_owned())
        .unwrap_or_default();
    let safe_message = scrub_upstream_text(model, &api_key, &failure.message);
    tracing::warn!(
        indexer_id = model.id,
        indexer = %model.name,
        error = %safe_message,
        "prowlarr feed indexer request failed"
    );
    if failure.retryable {
        let recorded = record_failure(state, model.id, &failure).await;
        let retry = recorded
            .as_ref()
            .and_then(|(_, until)| until.as_deref())
            .and_then(seconds_until_text)
            .or_else(|| failure.retry_after.map(duration_seconds))
            .unwrap_or(60)
            .max(1);
        return FeedError::too_many("Indexer is unavailable", retry);
    }
    match error {
        IndexerError::Unsupported(reason) => {
            FeedError::bad_request(203, format!("Function Not Available: {reason}"))
        }
        IndexerError::Indexer {
            code, description, ..
        } if (200..300).contains(&code) => {
            FeedError::bad_request(code, scrub_upstream_text(model, &api_key, &description))
        }
        IndexerError::ApiKey => FeedError::new(
            StatusCode::BAD_GATEWAY,
            500,
            "The indexer refused the API key",
        ),
        IndexerError::HttpStatus {
            status: 404 | 410,
            description,
            ..
        } => FeedError::new(
            StatusCode::GONE,
            410,
            scrub_upstream_text(model, &api_key, &description),
        ),
        other => FeedError::new(
            StatusCode::BAD_GATEWAY,
            500,
            scrub_upstream_text(model, &api_key, &other.to_string()),
        ),
    }
}

async fn ready_client(
    state: &AppState,
    model: &db::entities::indexers::Model,
) -> Result<Box<dyn Indexer>, FeedError> {
    let now = Utc::now();
    if let Some(until) = db::indexers::backed_off_until(model, now) {
        let message =
            skipped_message(model, now).unwrap_or_else(|| "Temporarily backed off".to_owned());
        return Err(FeedError::too_many(message, seconds_until(until, now)));
    }
    let api_key_secret = decrypt(&state.secrets, &model.api_key)
        .map_err(|_| FeedError::conflict("The stored API key cannot be read; enter it again"))?;
    if let Err(error) = IndexerFactory::check_kind(&model.kind) {
        return Err(FeedError::new(
            StatusCode::BAD_GATEWAY,
            500,
            error.message(),
        ));
    }
    let factory = IndexerFactory::new(state, &[model]).await;
    match factory.build(state, model, api_key_secret.expose()) {
        Ok(client) => Ok(client),
        Err(BuildError::Proxy(problem)) => Err(FeedError::new(
            StatusCode::BAD_GATEWAY,
            500,
            problem.detail.unwrap_or(problem.title),
        )),
        Err(error) => Err(FeedError::new(
            StatusCode::BAD_GATEWAY,
            500,
            error.message(),
        )),
    }
}

async fn feed(State(state): State<AppState>, Path(id): Path<String>, request: Request) -> Response {
    match feed_inner(&state, &id, request).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn feed_inner(
    state: &AppState,
    raw_id: &str,
    request: Request,
) -> Result<Response, FeedError> {
    let (parts, _) = request.into_parts();
    let query = QueryParams::parse(&parts.uri);
    let auth = authenticate(state, &parts, Permission::SearchRun).await?;
    let t_raw = query
        .non_empty("t")
        .ok_or_else(|| FeedError::bad_request(200, "Missing parameter (t)"))?;
    let id = parse_id(raw_id)?;
    let indexer = load_indexer(state, id).await?;
    let model = indexer.model;
    let request_spec = parse_request(&query, t_raw, &model)?;
    let limit = parse_u32_param(&query, "limit")?;
    let offset = parse_u32_param(&query, "offset")?.unwrap_or(0);
    let source = app_source(&parts.headers);
    let base = base_url(state, &parts);
    let expires_at_ms =
        now_ms().saturating_add(u64::try_from(LINK_TTL.as_millis()).unwrap_or(u64::MAX));
    let links = LinkContext {
        base: &base,
        api_key: &auth.key,
        key_id: auth.key_id,
        expires_at_ms,
    };

    let client = ready_client(state, &model).await?;
    let protocol = client.protocol();
    if !matches!(request_spec, FeedRequest::Caps) && limit == Some(0) {
        let xml = render_feed(state, &model, protocol, &[], &links)?;
        return Ok(xml_response(
            StatusCode::OK,
            "application/rss+xml; charset=utf-8",
            xml,
        ));
    }
    let client = recorded_client(
        state.indexer_history.clone(),
        client,
        model.id,
        model.name.clone(),
        source,
    );
    let cached_caps = state
        .indexer_caps
        .cached(model.id, &model.url, &model.kind, &model.api_key);
    let mut reserved = false;
    let (caps, caps_fetched) = match cached_caps {
        Some(caps) => (caps, false),
        None => {
            if let Some(limit) = indexer_limits::reserve_query(state, &model) {
                let retry = seconds_until_text(&limit.available_again).unwrap_or(60);
                return Err(FeedError::too_many(limit.message, retry));
            }
            reserved = true;
            match state
                .indexer_caps
                .caps_with_cache(
                    model.id,
                    &model.url,
                    &model.kind,
                    &model.api_key,
                    client.as_ref(),
                )
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    if is_local_indexer_error(&error) {
                        indexer_limits::refund_query(state, &model);
                    }
                    return Err(feed_indexer_error(state, &model, error).await);
                }
            }
        }
    };
    if matches!(request_spec, FeedRequest::Caps) {
        if reserved {
            if caps_fetched {
                record_success(state, model.id).await;
            } else {
                indexer_limits::refund_query(state, &model);
            }
        }
        return Ok(xml_response(
            StatusCode::OK,
            "application/xml; charset=utf-8",
            render_caps(&caps),
        ));
    }
    if let FeedRequest::Text {
        required_mode: Some(mode),
        ..
    } = &request_spec
        && !mode_available(&caps, *mode)
    {
        if reserved {
            indexer_limits::refund_query(state, &model);
        }
        let name = match mode {
            FeedMode::Music => "music",
            FeedMode::Book => "book",
            _ => "search",
        };
        return Err(FeedError::bad_request(
            203,
            format!("Function Not Available: the indexer does not support {name} search"),
        ));
    }
    if !reserved && let Some(limit) = indexer_limits::reserve_query(state, &model) {
        let retry = seconds_until_text(&limit.available_again).unwrap_or(60);
        return Err(FeedError::too_many(limit.message, retry));
    }
    let page = PageRequest { limit, offset };
    let found = match &request_spec {
        FeedRequest::Caps => unreachable!("caps is handled before searching"),
        FeedRequest::Movie(query) => client.search_movie_page(&caps, query, page).await,
        FeedRequest::Tv(query) => client.search_tv_page(&caps, query, page).await,
        FeedRequest::Text {
            query, categories, ..
        } => {
            client
                .search_text_page(&caps, query, categories, page)
                .await
        }
        FeedRequest::Latest { categories, mode } => client
            .latest_page(&caps, categories, page, *mode)
            .await
            .map(|page| page.releases),
    };
    let mut releases = match found {
        Ok(releases) => releases,
        Err(error) => {
            if is_local_indexer_error(&error) {
                indexer_limits::refund_query(state, &model);
            }
            return Err(feed_indexer_error(state, &model, error).await);
        }
    };
    record_success(state, model.id).await;
    if let Some(limit) = limit.filter(|limit| *limit > 0) {
        let max = caps.limits_max.filter(|limit| *limit > 0);
        let effective = max.map_or(limit, |max| limit.min(max));
        let take = usize::try_from(effective).unwrap_or(usize::MAX);
        releases.truncate(take);
    }
    let xml = render_feed(state, &model, protocol, &releases, &links)?;
    Ok(xml_response(
        StatusCode::OK,
        "application/rss+xml; charset=utf-8",
        xml,
    ))
}

fn safe_filename(file: &str) -> String {
    let mut name: String = file
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric()
                || matches!(ch, ' ' | '.' | '-' | '_' | '(' | ')' | '[' | ']')
            {
                ch
            } else {
                '_'
            }
        })
        .collect();
    name = name.trim_matches(|ch| ch == ' ' || ch == '.').to_owned();
    if name.is_empty() {
        name = "release".to_owned();
    }
    name.truncate(150);
    name
}

fn file_response(bytes: Vec<u8>, file: &str, protocol: Protocol) -> Response {
    let (extension, mime) = match protocol {
        Protocol::Torrent => ("torrent", "application/x-bittorrent"),
        Protocol::Usenet => ("nzb", "application/x-nzb"),
    };
    let filename = format!("{}.{}", safe_filename(file), extension);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn redirect_response(location: &str) -> Result<Response, FeedError> {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .map_err(|_| FeedError::internal())
}

async fn download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    match download_inner(&state, &id, request).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn download_inner(
    state: &AppState,
    raw_id: &str,
    request: Request,
) -> Result<Response, FeedError> {
    let (parts, _) = request.into_parts();
    let query = QueryParams::parse(&parts.uri);
    let auth = authenticate(state, &parts, Permission::ReleaseGrab).await?;
    let id = parse_id(raw_id)?;
    let indexer = load_indexer(state, id).await?;
    let model = indexer.model;
    let source = app_source(&parts.headers);

    let token = query
        .non_empty("link")
        .ok_or_else(|| FeedError::bad_request(200, "Missing parameter (link)"))?;
    let file = query
        .non_empty("file")
        .ok_or_else(|| FeedError::bad_request(200, "Missing parameter (file)"))?;
    let ticket = match open_ticket(state, token, now_ms()) {
        Ok(ticket) => ticket,
        Err(TicketError::Invalid) => {
            return Err(FeedError::bad_request(201, "Invalid download link"));
        }
        Err(TicketError::Expired) => {
            return Err(FeedError::new(
                StatusCode::GONE,
                410,
                "Download link has expired",
            ));
        }
    };
    if ticket.indexer_id != id || ticket.key_id != auth.key_id || ticket.file != file {
        return Err(FeedError::bad_request(201, "Invalid download link"));
    }

    let client = ready_client(state, &model).await?;
    if let Some(limit) = indexer_limits::reserve_grab(state, &model, false) {
        let retry = seconds_until_text(&limit.available_again).unwrap_or(60);
        return Err(FeedError::too_many(limit.message, retry));
    }

    let target = ticket.target.trim();
    if is_magnet_link(target) {
        let started = Instant::now();
        return match redirect_response(target) {
            Ok(response) => {
                record_grab(
                    &state.indexer_history,
                    Some(model.id),
                    &model.name,
                    source,
                    started,
                    true,
                );
                Ok(response)
            }
            Err(error) => {
                indexer_limits::refund_grab(state, &model);
                Err(error)
            }
        };
    }

    let protocol = client.protocol();
    let release = IndexerRelease {
        protocol,
        title: ticket.file.clone(),
        guid: String::new(),
        size: None,
        download_url: Some(ticket.target.clone()),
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
    };
    let started = Instant::now();
    match client.download_release(&release).await {
        Ok(DownloadedRelease::File(bytes)) => {
            record_success(state, model.id).await;
            record_grab(
                &state.indexer_history,
                Some(model.id),
                &model.name,
                source,
                started,
                true,
            );
            Ok(file_response(bytes, &ticket.file, protocol))
        }
        Ok(DownloadedRelease::Magnet(link)) => match redirect_response(&link) {
            Ok(response) => {
                record_success(state, model.id).await;
                record_grab(
                    &state.indexer_history,
                    Some(model.id),
                    &model.name,
                    source,
                    started,
                    true,
                );
                Ok(response)
            }
            Err(error) => {
                record_grab(
                    &state.indexer_history,
                    Some(model.id),
                    &model.name,
                    source,
                    started,
                    false,
                );
                Err(error)
            }
        },
        Err(error) => {
            let local = is_local_indexer_error(&error);
            if local {
                indexer_limits::refund_grab(state, &model);
            }
            let failure = feed_indexer_error(state, &model, error).await;
            if !local {
                record_grab(
                    &state.indexer_history,
                    Some(model.id),
                    &model.name,
                    source,
                    started,
                    false,
                );
            }
            Err(failure)
        }
    }
}

fn is_magnet_link(target: &str) -> bool {
    url::Url::parse(target)
        .ok()
        .is_some_and(|url| url.scheme() == "magnet")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket() -> Ticket {
        Ticket {
            indexer_id: 7,
            key_id: 3,
            target: "http://tracker.example/dl?passkey=secret".to_owned(),
            file: "The Matrix".to_owned(),
            expires_at_ms: 1_000,
        }
    }

    #[test]
    fn xml_escape_covers_markup_and_control_chars() {
        assert_eq!(
            xml_escape("a&b<c>\"d\"'e'\u{1}"),
            "a&amp;b&lt;c&gt;&quot;d&quot;&apos;e&apos;"
        );
    }

    #[test]
    fn app_source_parses_user_agents_and_the_prowlarr_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            "Sonarr/4.0.0 (windows)".parse().unwrap(),
        );
        assert_eq!(app_source(&headers), Source::Sonarr);
        headers.insert(header::USER_AGENT, "Radarr/5.0".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Radarr);
        headers.insert(header::USER_AGENT, "Lidarr/2.0".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Lidarr);
        headers.insert(header::USER_AGENT, "Mozilla/5.0".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Other);
        headers.insert("x-prowlarr-client", "1".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Prowlarr);
        headers.insert(header::USER_AGENT, "Sonarr/4.0".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Sonarr);
        headers.insert("x-prowlarr-client", "Lidarr".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Lidarr);
        headers.insert("x-prowlarr-client", "0".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Sonarr);
        headers.remove(header::USER_AGENT);
        headers.insert("x-prowlarr-client", "0".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Other);
        headers.insert("x-prowlarr-client", "Prowlarr".parse().unwrap());
        assert_eq!(app_source(&headers), Source::Prowlarr);
        assert_eq!(Source::for_app(Some("whisparr")), Source::Whisparr);
        assert_eq!(Source::for_app(Some("unknown")), Source::Other);
    }

    #[tokio::test]
    async fn base_url_trusts_forwarded_proto_only_from_a_trusted_proxy() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let request = Request::builder()
            .uri("/prowlarr/1/api")
            .header(header::HOST, "feed.example")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap();
        let (parts, _) = request.into_parts();
        assert_eq!(base_url(&state, &parts), "http://feed.example");

        let bad_host = Request::builder()
            .uri("/prowlarr/1/api")
            .header(header::HOST, "evil.example/path")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap();
        let (bad_parts, _) = bad_host.into_parts();
        assert_eq!(base_url(&state, &bad_parts), "http://localhost");

        let proxies = crate::audit::parse_trusted_proxies(Some("127.0.0.1/32")).unwrap();
        let state = state.with_trusted_proxies(proxies);
        let mut trusted = Request::builder()
            .uri("/prowlarr/1/api")
            .header(header::HOST, "feed.example")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap();
        trusted
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                12345,
            ))));
        let (trusted_parts, _) = trusted.into_parts();
        assert_eq!(base_url(&state, &trusted_parts), "https://feed.example");
    }

    #[test]
    fn caps_clamps_a_default_limit_above_the_maximum() {
        let caps = Caps {
            limits_max: Some(30),
            limits_default: Some(100),
            ..Caps::default()
        };
        let xml = render_caps(&caps);
        assert!(xml.contains(r#"<limits max="30" default="30" />"#), "{xml}");
    }

    #[tokio::test]
    async fn an_expired_download_link_is_refused_with_410() {
        use axum::body::to_bytes;
        use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};

        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        db::testing::insert_user(&state.db, "u1").await;
        for permission in ["search:run", "release:grab"] {
            db::entities::user_permissions::ActiveModel {
                user_id: Set("u1".to_owned()),
                permission: Set(permission.to_owned()),
                all_libraries: Set(true),
            }
            .insert(&state.db)
            .await
            .unwrap();
        }
        let key = "download-key";
        let permissions =
            std::collections::BTreeSet::from(["search:run".to_owned(), "release:grab".to_owned()]);
        let stored_key = db::api_keys::create(
            &state.db,
            "u1",
            "Feed",
            &crate::api_keys::hash(key),
            key,
            &permissions,
        )
        .await
        .unwrap();
        let encrypted = db::secret::encrypt(&state.secrets, &db::secret::Secret::new("upstream"));
        let indexer = db::entities::indexers::ActiveModel {
            name: Set("Tracker".to_owned()),
            kind: Set("torznab".to_owned()),
            url: Set("http://127.0.0.1:9/api".to_owned()),
            api_key: Set(encrypted),
            categories: Set(serde_json::json!([2000])),
            tv_categories: Set(serde_json::json!([])),
            priority: Set(25),
            enabled: Set(true),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        let ticket = Ticket {
            indexer_id: indexer.id,
            key_id: stored_key.id,
            target: "http://tracker.example/file.torrent".to_owned(),
            file: "Release".to_owned(),
            expires_at_ms: now_ms().saturating_sub(1_000),
        };
        let token = seal_ticket(&state, &ticket).unwrap();
        let request = Request::builder()
            .uri(format!(
                "/prowlarr/{}/download?apikey={key}&link={token}&file=Release",
                indexer.id
            ))
            .header(header::HOST, "unseenarr.test")
            .body(Body::empty())
            .unwrap();
        let response = download(State(state.clone()), Path(indexer.id.to_string()), request).await;
        assert_eq!(response.status(), StatusCode::GONE);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8_lossy(&bytes);
        assert!(body.contains("<error code=\"410\""), "{body}");
    }

    #[tokio::test]
    async fn recording_indexer_keeps_the_wrapped_protocol() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let inner: Box<dyn Indexer> = Box::new(unseenarr_core::indexer::NewznabIndexer::new(
            state.http.clone(),
            "http://indexer.test/api",
            "key",
            Duration::ZERO,
            Default::default(),
        ));
        let recorded = recorded_client(
            state.indexer_history.clone(),
            inner,
            1,
            "Usenet".to_owned(),
            Source::Other,
        );
        assert_eq!(recorded.protocol(), Protocol::Usenet);
    }

    #[tokio::test]
    async fn a_ticket_round_trips_and_rejects_tampering_and_expiry() {
        let (db, _dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let sealed = seal_ticket(&state, &ticket()).unwrap();
        assert!(!sealed.contains("tracker.example"));
        assert_ne!(sealed, seal_ticket(&state, &ticket()).unwrap());
        let opened = open_ticket(&state, &sealed, 999).unwrap();
        assert_eq!(opened.indexer_id, 7);
        assert_eq!(opened.key_id, 3);
        assert_eq!(opened.target, ticket().target);
        assert_eq!(
            open_ticket(&state, &sealed, 1_000).unwrap_err(),
            TicketError::Expired
        );
        let mut tampered = sealed.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert_eq!(
            open_ticket(&state, &tampered, 999).unwrap_err(),
            TicketError::Invalid
        );
    }

    #[test]
    fn caps_lists_standard_parents_with_subcategories_and_modes() {
        let caps = Caps {
            search: Some(unseenarr_core::indexer::SearchMode {
                params: vec!["q".to_owned()],
            }),
            movie_search: Some(unseenarr_core::indexer::SearchMode {
                params: vec!["q".to_owned(), "imdbid".to_owned()],
            }),
            tv_search: None,
            music_search: Some(unseenarr_core::indexer::SearchMode {
                params: vec!["q".to_owned(), "artist".to_owned(), "album".to_owned()],
            }),
            book_search: None,
            limits_max: Some(50),
            limits_default: Some(25),
            retention_days: Some(7),
            categories: vec![
                Category {
                    id: 2040,
                    name: "Movies/HD".to_owned(),
                },
                Category {
                    id: 2000,
                    name: "Movies".to_owned(),
                },
                Category {
                    id: 3040,
                    name: "Audio/Lossless".to_owned(),
                },
            ],
        };
        let xml = render_caps(&caps);
        assert!(xml.contains(r#"<limits max="50" default="25" />"#));
        assert!(xml.contains(r#"<retention days="7" />"#));
        assert!(xml.contains(r#"<movie-search available="yes" supportedParams="q,imdbid" />"#));
        assert!(xml.contains(r#"<category id="2000" name="Movies">"#));
        assert!(xml.contains(r#"<subcat id="2040" name="Movies/HD" />"#));
        assert!(xml.contains(r#"<category id="3000" name="Audio">"#));
        assert!(
            xml.contains(r#"<music-search available="yes" supportedParams="q,artist,album" />"#)
        );
        assert!(
            xml.contains(r#"<audio-search available="yes" supportedParams="q,artist,album" />"#)
        );
        assert!(xml.contains(r#"<book-search available="no" supportedParams="" />"#));
    }
}
