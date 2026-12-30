//! The indexer trait (issue #703, docs/08-integrations.md).
//!
//! Route and sync code depends on this trait and the common types only. The
//! factory is the one place that maps a stored kind to an implementation.
//! Pacing and the proxy live in the HTTP transport every implementation
//! shares.

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use roxmltree::Document;

use crate::http::{OutboundClient, RequestPacer, UrlError};
use crate::scoring::Protocol;

/// Stored kind of a Torznab indexer.
pub const TORZNAB: &str = "torznab";
/// Stored kind of a Newznab indexer.
pub const NEWZNAB: &str = "newznab";
/// Radarr indexer flag for a freeleech release (`G_Freeleech`).
pub const INDEXER_FLAG_FREELEECH: i32 = 1;

/// Why an indexer call failed.
#[derive(Debug, PartialEq, Eq)]
pub enum IndexerError {
    /// The URL failed the outbound check.
    Url(UrlError),
    /// The indexer answered, and refused the API key (error codes 100 to 109,
    /// or HTTP 401 and 403).
    ApiKey,
    /// The indexer answered with an `<error>` element.
    Indexer {
        code: u32,
        description: String,
        retry_after: Option<Duration>,
    },
    /// HTTP 429, or a rate-limit error code. The caller backs off for
    /// `retry_after`, when the indexer said how long.
    RateLimited { retry_after: Option<Duration> },
    /// A non-success HTTP response without a more specific protocol error.
    HttpStatus {
        status: u16,
        description: String,
        retry_after: Option<Duration>,
    },
    /// The indexer's advertised capabilities cannot serve this request
    /// (no search mode for it, or a missing required query field). This is
    /// a configuration gap, not a failure of the indexer.
    Unsupported(String),
    /// No answer, or an answer that is not an indexer feed.
    Unavailable(String),
}

impl fmt::Display for IndexerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(f, "{error}"),
            Self::ApiKey => f.write_str("the indexer refused the API key"),
            Self::Indexer {
                code, description, ..
            } => write!(f, "the indexer answered error {code}: {description}"),
            Self::RateLimited {
                retry_after: Some(wait),
            } => write!(
                f,
                "the indexer is rate limiting; retry in {} s",
                wait.as_secs()
            ),
            Self::RateLimited { retry_after: None } => f.write_str("the indexer is rate limiting"),
            Self::HttpStatus {
                status,
                description,
                ..
            } => write!(f, "the indexer answered HTTP {status}: {description}"),
            Self::Unsupported(reason) => f.write_str(reason),
            Self::Unavailable(reason) => write!(f, "the indexer is not available: {reason}"),
        }
    }
}

impl std::error::Error for IndexerError {}

impl From<UrlError> for IndexerError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

impl IndexerError {
    /// Maps a transport failure into a protocol error. Newznab treats XML
    /// error codes 500 and 501 as rate limits; Torznab treats only 429 that
    /// way.
    pub(crate) fn from_http(failure: HttpFailure, newznab_limits: bool) -> Self {
        match failure {
            HttpFailure::Url(error) => Self::Url(error),
            HttpFailure::ApiKey => Self::ApiKey,
            HttpFailure::RateLimited { retry_after } => Self::RateLimited { retry_after },
            HttpFailure::HttpStatus {
                status,
                description,
                retry_after,
            } => Self::HttpStatus {
                status,
                description,
                retry_after,
            },
            HttpFailure::Unavailable(reason) => Self::Unavailable(reason),
            HttpFailure::ErrorElement {
                code,
                description,
                status,
                retry_after,
            } => {
                let error =
                    Self::from_error_element(code, description, retry_after, newznab_limits);
                if status.is_server_error() && !matches!(error, Self::RateLimited { .. }) {
                    Self::HttpStatus {
                        status: status.as_u16(),
                        description: error.to_string(),
                        retry_after,
                    }
                } else {
                    error
                }
            }
        }
    }

    pub(crate) fn from_error_element(
        code: u32,
        description: String,
        retry_after: Option<Duration>,
        newznab_limits: bool,
    ) -> Self {
        match code {
            100..110 => Self::ApiKey,
            _ if code == 429 || (newznab_limits && matches!(code, 500 | 501)) => {
                Self::RateLimited { retry_after }
            }
            _ => Self::Indexer {
                code,
                description,
                retry_after,
            },
        }
    }
}

/// One search mode of `caps` and the parameters it accepts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SearchMode {
    pub params: Vec<String>,
}

impl SearchMode {
    pub fn supports(&self, param: &str) -> bool {
        self.params.iter().any(|p| p == param)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    pub id: u32,
    pub name: String,
}

/// What an indexer says it can do.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Caps {
    /// `None` when the mode is missing or `available="no"`.
    pub search: Option<SearchMode>,
    pub movie_search: Option<SearchMode>,
    pub tv_search: Option<SearchMode>,
    /// Maximum and default result limits from `<limits max= default=/>`.
    pub limits_max: Option<u32>,
    pub limits_default: Option<u32>,
    /// Advertised Usenet retention in days from `<retention days=/>`.
    pub retention_days: Option<u32>,
    /// Categories and sub-categories in one list.
    pub categories: Vec<Category>,
}

impl Caps {
    /// The page size an indexer allows for paged requests, when its caps
    /// describe result limits. A positive default is clamped to the maximum
    /// when both are present; either one alone is used as given. A missing or
    /// zero limit means the caps do not describe paging.
    pub fn page_size(&self) -> Option<u32> {
        let max = self.limits_max.filter(|limit| *limit > 0);
        let default = self.limits_default.filter(|limit| *limit > 0);
        match (default, max) {
            (Some(default), Some(max)) => Some(default.min(max)),
            (Some(default), None) => Some(default),
            (None, Some(max)) => Some(max),
            (None, None) => None,
        }
    }
}

/// What to look for in a movie search.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MovieQuery {
    pub tmdb_id: Option<i32>,
    /// With or without the `tt` prefix.
    pub imdb_id: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    /// Indexer category ids; empty searches every category.
    pub categories: Vec<i32>,
}

/// What to look for in a TV search: one episode (`season` and `episode`), or
/// a whole season (`season` alone, for a season pack).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TvQuery {
    pub tvdb_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    /// With or without the `tt` prefix.
    pub imdb_id: Option<String>,
    pub title: String,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    /// Indexer category ids; empty searches every category.
    pub categories: Vec<i32>,
}

/// One release from a torrent or Usenet indexer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerRelease {
    pub protocol: Protocol,
    pub title: String,
    pub guid: String,
    pub size: Option<u64>,
    pub download_url: Option<String>,
    pub magnet_url: Option<String>,
    /// Lower case hex.
    pub info_hash: Option<String>,
    pub seeders: Option<u32>,
    pub peers: Option<u32>,
    pub published: Option<DateTime<Utc>>,
    /// Posting date on Usenet (`usenetdate`), when the indexer sent one.
    pub usenet_date: Option<DateTime<Utc>>,
    pub categories: Vec<u32>,
    pub grabs: Option<u32>,
    /// Normalized IMDb id with the `tt` prefix.
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i32>,
    pub files: Option<u32>,
    pub poster: Option<String>,
    pub group: Option<String>,
    /// `Some(true)` when the release is password protected.
    pub password_protected: Option<bool>,
    /// Radarr indexer flags (`G_Freeleech` is 1, `Internal` is 32, and so on).
    pub indexer_flags: Vec<i32>,
}

impl IndexerRelease {
    /// Posting date on Usenet (`usenetdate` falling back to `pubDate`) for
    /// NZBs, or `pubDate` for torrents.
    pub fn posted_at(&self) -> Option<DateTime<Utc>> {
        match self.protocol {
            Protocol::Usenet => self.usenet_date.or(self.published),
            Protocol::Torrent => self.published,
        }
    }

    /// Leechers of a torrent, when both peer and seeder counts are known.
    pub fn leechers(&self) -> Option<u32> {
        match self.protocol {
            Protocol::Torrent => self
                .peers
                .zip(self.seeders)
                .map(|(peers, seeders)| peers.saturating_sub(seeders)),
            Protocol::Usenet => None,
        }
    }
}

impl From<crate::torznab::Release> for IndexerRelease {
    fn from(release: crate::torznab::Release) -> Self {
        Self {
            protocol: Protocol::Torrent,
            title: release.title,
            guid: release.guid,
            size: release.size,
            download_url: release.download_url,
            magnet_url: release.magnet_url,
            info_hash: release.info_hash,
            seeders: release.seeders,
            peers: release.peers,
            published: release.published,
            usenet_date: None,
            categories: release.categories,
            grabs: None,
            imdb_id: None,
            tmdb_id: None,
            files: None,
            poster: None,
            group: None,
            password_protected: None,
            indexer_flags: release.indexer_flags,
        }
    }
}

impl From<crate::newznab::NzbRelease> for IndexerRelease {
    fn from(release: crate::newznab::NzbRelease) -> Self {
        Self {
            protocol: Protocol::Usenet,
            title: release.title,
            guid: release.guid,
            size: release.size,
            download_url: Some(release.download_url),
            magnet_url: None,
            info_hash: None,
            seeders: None,
            peers: None,
            published: release.published,
            usenet_date: release.usenet_date,
            categories: release.categories,
            grabs: release.grabs,
            imdb_id: release.imdb_id,
            tmdb_id: release.tmdb_id,
            files: release.files,
            poster: release.poster,
            group: release.group,
            password_protected: release.password_protected,
            indexer_flags: release.indexer_flags,
        }
    }
}

/// One page of an RSS or latest-releases feed: the releases that parsed and
/// the number of raw `<item>` elements the page held before skipped items and
/// repeated GUIDs were removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedPage<T> {
    pub releases: Vec<T>,
    pub item_count: u32,
}

/// One indexer implementation. Callers use this trait only, never a stored
/// kind.
#[async_trait]
pub trait Indexer: Send + Sync {
    async fn caps(&self) -> Result<Caps, IndexerError>;
    async fn search_movie(
        &self,
        caps: &Caps,
        query: &MovieQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError>;
    async fn search_tv(
        &self,
        caps: &Caps,
        query: &TvQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError>;
    async fn search_text(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
    ) -> Result<Vec<IndexerRelease>, IndexerError>;
    /// The newest releases, for RSS sync, starting `offset` results into the
    /// feed when the caps describe a page size. Without limits `offset` is
    /// ignored and the first page is returned.
    async fn latest(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError>;
    /// Downloads the release file, or the release's HTTP download address.
    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError>;
    /// Reads `caps` and asks for one item, so a key refused only by search is
    /// found too.
    async fn test(&self) -> Result<Caps, IndexerError>;
}

/// Adds `limit` and `offset` to a query when `caps` describe a page size. The
/// first page sends no `offset`.
pub(crate) fn append_page(params: &mut Vec<(&'static str, String)>, caps: &Caps, offset: u32) {
    let Some(limit) = caps.page_size() else {
        return;
    };
    params.push(("limit", limit.to_string()));
    if offset > 0 {
        params.push(("offset", offset.to_string()));
    }
}

/// Reads the newest releases of one indexer page by page for RSS sync. It
/// stops at a page with no raw items or whose releases were all seen on
/// earlier pages, the page that holds `last_guid`, or after `max_pages`
/// pages. The offset advances by the page's raw item count, not by the
/// number of releases that parsed. Without a last seen item, or with caps
/// that give no page size, it reads one page.
pub async fn latest_pages(
    client: &dyn Indexer,
    caps: &Caps,
    category_ids: &[i32],
    last_guid: Option<&str>,
    max_pages: usize,
) -> Result<Vec<IndexerRelease>, IndexerError> {
    let Some(last_guid) = last_guid else {
        return Ok(client.latest(caps, category_ids, 0).await?.releases);
    };
    if caps.page_size().is_none() {
        return Ok(client.latest(caps, category_ids, 0).await?.releases);
    }
    let mut releases = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = 0u32;
    for _ in 0..max_pages {
        let page = client.latest(caps, category_ids, offset).await?;
        if page.item_count == 0 {
            break;
        }
        if page
            .releases
            .iter()
            .all(|release| seen.contains(&release.guid))
        {
            break;
        }
        let reached_last = page
            .releases
            .iter()
            .any(|release| release.guid == last_guid);
        for release in page.releases {
            if seen.insert(release.guid.clone()) {
                releases.push(release);
            }
        }
        if reached_last {
            break;
        }
        offset = offset.saturating_add(page.item_count);
    }
    Ok(releases)
}

/// The stored kinds with an implementation.
pub const SUPPORTED_KINDS: &[&str] = &[TORZNAB, NEWZNAB];

/// Whether a stored kind has an implementation.
pub fn is_supported_kind(kind: &str) -> bool {
    SUPPORTED_KINDS.contains(&kind)
}

/// Builds the implementation for a stored kind. This is the only place that
/// matches on the kind.
pub fn build(
    kind: &str,
    http: OutboundClient,
    base_url: &str,
    api_key: &str,
    min_delay: Duration,
    pacer: RequestPacer,
) -> Option<Box<dyn Indexer>> {
    match kind {
        TORZNAB => Some(Box::new(TorznabIndexer::new(
            http, base_url, api_key, min_delay, pacer,
        ))),
        NEWZNAB => Some(Box::new(NewznabIndexer::new(
            http, base_url, api_key, min_delay, pacer,
        ))),
        _ => None,
    }
}

fn releases_from_torznab(releases: Vec<crate::torznab::Release>) -> Vec<IndexerRelease> {
    releases.into_iter().map(IndexerRelease::from).collect()
}

fn releases_from_newznab(releases: Vec<crate::newznab::NzbRelease>) -> Vec<IndexerRelease> {
    releases.into_iter().map(IndexerRelease::from).collect()
}

fn download_url(release: &IndexerRelease) -> Result<&str, IndexerError> {
    release
        .download_url
        .as_deref()
        .ok_or_else(|| IndexerError::Unsupported("the release has no downloadable file".to_owned()))
}

/// Torznab implementation of [`Indexer`].
pub struct TorznabIndexer {
    client: crate::torznab::TorznabClient,
}

impl TorznabIndexer {
    fn new(
        http: OutboundClient,
        base_url: &str,
        api_key: &str,
        min_delay: Duration,
        pacer: RequestPacer,
    ) -> Self {
        Self {
            client: crate::torznab::TorznabClient::new(http, base_url, api_key)
                .with_min_delay(min_delay, pacer),
        }
    }
}

#[async_trait]
impl Indexer for TorznabIndexer {
    async fn caps(&self) -> Result<Caps, IndexerError> {
        self.client.caps().await
    }

    async fn search_movie(
        &self,
        caps: &Caps,
        query: &MovieQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_movie(caps, query)
            .await
            .map(releases_from_torznab)
    }

    async fn search_tv(
        &self,
        caps: &Caps,
        query: &TvQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_tv(caps, query)
            .await
            .map(releases_from_torznab)
    }

    async fn search_text(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_text(caps, query, category_ids)
            .await
            .map(releases_from_torznab)
    }

    async fn latest(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        self.client
            .latest(caps, category_ids, offset)
            .await
            .map(|page| FeedPage {
                releases: releases_from_torznab(page.releases),
                item_count: page.item_count,
            })
    }

    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        self.client.download(download_url(release)?).await
    }

    async fn test(&self) -> Result<Caps, IndexerError> {
        self.client.test().await
    }
}

/// Newznab implementation of [`Indexer`].
pub struct NewznabIndexer {
    client: crate::newznab::NewznabClient,
}

impl NewznabIndexer {
    fn new(
        http: OutboundClient,
        base_url: &str,
        api_key: &str,
        min_delay: Duration,
        pacer: RequestPacer,
    ) -> Self {
        Self {
            client: crate::newznab::NewznabClient::new(http, base_url, api_key)
                .with_min_delay(min_delay, pacer),
        }
    }
}

#[async_trait]
impl Indexer for NewznabIndexer {
    async fn caps(&self) -> Result<Caps, IndexerError> {
        self.client.caps().await
    }

    async fn search_movie(
        &self,
        caps: &Caps,
        query: &MovieQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_movie(caps, query)
            .await
            .map(releases_from_newznab)
    }

    async fn search_tv(
        &self,
        caps: &Caps,
        query: &TvQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_tv(caps, query)
            .await
            .map(releases_from_newznab)
    }

    async fn search_text(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_text(caps, query, category_ids)
            .await
            .map(releases_from_newznab)
    }

    async fn latest(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        self.client
            .rss(caps, category_ids, offset)
            .await
            .map(|page| FeedPage {
                releases: releases_from_newznab(page.releases),
                item_count: page.item_count,
            })
    }

    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        self.client.download(download_url(release)?).await
    }

    async fn test(&self) -> Result<Caps, IndexerError> {
        self.client.test().await
    }
}

/// Why one HTTP request failed, before the protocol maps it to an error.
#[derive(Debug)]
pub(crate) enum HttpFailure {
    Url(UrlError),
    ApiKey,
    ErrorElement {
        code: u32,
        description: String,
        status: StatusCode,
        retry_after: Option<Duration>,
    },
    RateLimited {
        retry_after: Option<Duration>,
    },
    HttpStatus {
        status: u16,
        description: String,
        retry_after: Option<Duration>,
    },
    Unavailable(String),
}

/// The HTTP client shared by every indexer implementation. It applies the
/// proxy from the injected [`OutboundClient`], spaces requests with the
/// shared pacer and removes the API key from every error text.
pub(crate) struct IndexerHttp {
    http: OutboundClient,
    base_url: String,
    api_key: String,
    min_delay: Duration,
    pacer: RequestPacer,
}

impl IndexerHttp {
    pub(crate) fn new(http: OutboundClient, base_url: &str, api_key: &str) -> Self {
        Self {
            http,
            base_url: base_url.to_owned(),
            api_key: api_key.to_owned(),
            min_delay: Duration::ZERO,
            pacer: RequestPacer::default(),
        }
    }

    /// Sets the minimum delay between requests made through this client.
    /// `pacer` shares the last request time with the other clients for the
    /// same indexer (issue #336), so caps, search and RSS calls are spaced.
    pub(crate) fn with_min_delay(mut self, delay: Duration, pacer: RequestPacer) -> Self {
        self.min_delay = delay;
        self.pacer = pacer;
        self
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    fn scrub(&self, mut text: String) -> String {
        if !self.api_key.is_empty() {
            text = text.replace(self.api_key.as_str(), "[redacted]");
        }
        text
    }

    fn unavailable(&self, error: reqwest::Error) -> String {
        // `without_url`: the URL carries the API key.
        self.scrub(error.without_url().to_string())
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, HttpFailure> {
        self.pacer.wait(self.min_delay).await;
        request
            .send()
            .await
            .map_err(|error| HttpFailure::Unavailable(self.unavailable(error)))
    }

    fn error_element(
        &self,
        body: &str,
        status: StatusCode,
        retry_after: Option<Duration>,
    ) -> Option<HttpFailure> {
        let document = Document::parse(body).ok()?;
        let root = document.root_element();
        if root.tag_name().name() != "error" {
            return None;
        }
        let code = root
            .attribute("code")
            .and_then(|code| code.parse().ok())
            .unwrap_or(900);
        let description = self.scrub(root.attribute("description").unwrap_or_default().to_owned());
        Some(HttpFailure::ErrorElement {
            code,
            description,
            status,
            retry_after,
        })
    }

    pub(crate) async fn get(
        &self,
        params: &[(&'static str, String)],
    ) -> Result<String, HttpFailure> {
        let request = self
            .http
            .request(Method::GET, &self.base_url)
            .map_err(HttpFailure::Url)?
            .query(&[("apikey", self.api_key.as_str())])
            .query(params);
        let response = self.send(request).await?;
        let status = response.status();
        let retry_after = crate::http::retry_after(response.headers());
        let body = response
            .text()
            .await
            .map_err(|error| HttpFailure::Unavailable(self.unavailable(error)))?;
        // Indexers put the error element on 200 and on 4xx/5xx alike.
        if let Some(failure) = self.error_element(&body, status, retry_after) {
            return Err(failure);
        }
        match status {
            StatusCode::TOO_MANY_REQUESTS => Err(HttpFailure::RateLimited { retry_after }),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(HttpFailure::ApiKey),
            status if status.is_success() => Ok(body),
            status => Err(HttpFailure::HttpStatus {
                status: status.as_u16(),
                description: self.scrub(snippet(&body)),
                retry_after,
            }),
        }
    }

    pub(crate) async fn get_file(&self, url: &str) -> Result<Vec<u8>, HttpFailure> {
        let request = self
            .http
            .request(Method::GET, url)
            .map_err(HttpFailure::Url)?;
        let response = self.send(request).await?;
        let status = response.status();
        let retry_after = crate::http::retry_after(response.headers());
        match status {
            StatusCode::TOO_MANY_REQUESTS => Err(HttpFailure::RateLimited { retry_after }),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(HttpFailure::ApiKey),
            status if status.is_success() => {
                let body = response
                    .bytes()
                    .await
                    .map_err(|error| HttpFailure::Unavailable(self.unavailable(error)))?;
                if let Ok(text) = std::str::from_utf8(&body)
                    && let Some(failure) = self.error_element(text, status, retry_after)
                {
                    return Err(failure);
                }
                Ok(body.to_vec())
            }
            status => {
                let body = response
                    .text()
                    .await
                    .map_err(|error| HttpFailure::Unavailable(self.unavailable(error)))?;
                Err(HttpFailure::HttpStatus {
                    status: status.as_u16(),
                    description: self.scrub(snippet(&body)),
                    retry_after,
                })
            }
        }
    }
}

/// The first words of a body, to tell an indexer message from a proxy page.
fn snippet(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

#[cfg(test)]
mod tests;
