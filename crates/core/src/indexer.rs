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
use reqwest::header::LOCATION;
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use roxmltree::Document;
use url::Url;

use crate::http::{MAX_RESPONSE_BYTES, OutboundClient, RequestPacer, UrlError};
use crate::scoring::Protocol;

/// Stored kind of a Torznab indexer.
pub const TORZNAB: &str = "torznab";
/// Stored kind of a Newznab indexer.
pub const NEWZNAB: &str = "newznab";
/// Stored kind of a Cardigann definition indexer.
pub const CARDIGANN: &str = "cardigann";
/// Radarr indexer flag for a freeleech release (`G_Freeleech`).
pub const INDEXER_FLAG_FREELEECH: i32 = 1;

/// What fetching a release file produced: the file bytes, or a magnet link
/// when a torrent download redirects to one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadedRelease {
    File(Vec<u8>),
    Magnet(String),
}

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
    /// A definition rule, an allowlist refusal or the tracker's own error
    /// block stopped the request. Waiting will not fix it.
    Definition(String),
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
            Self::Definition(reason) => f.write_str(reason),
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
                if status.is_server_error()
                    && !matches!(error, Self::RateLimited { .. } | Self::ApiKey)
                {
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
    pub music_search: Option<SearchMode>,
    pub book_search: Option<SearchMode>,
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

/// The mode a latest-releases feed request asks upstream for. `Auto` keeps
/// the RSS preference: movie when advertised, else plain search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FeedMode {
    #[default]
    Auto,
    Movie,
    Tv,
    Music,
    Book,
    Search,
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
#[derive(Debug, Clone, PartialEq)]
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
    /// Tracker minimum ratio the release carries, when known.
    pub minimum_ratio: Option<f64>,
    /// Tracker minimum seed time in seconds the release carries, when known.
    pub minimum_seed_time_seconds: Option<i64>,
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
            minimum_ratio: release.minimum_ratio,
            minimum_seed_time_seconds: release.minimum_seed_time_seconds,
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
            minimum_ratio: None,
            minimum_seed_time_seconds: None,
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

/// A requested page of a feed query. `limit` is clamped to the indexer's
/// advertised maximum; `None` uses the caps page size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PageRequest {
    pub limit: Option<u32>,
    pub offset: u32,
}

/// One indexer implementation. Callers use this trait only, never a stored
/// kind.
#[async_trait]
pub trait Indexer: Send + Sync {
    /// The release protocol the implementation serves.
    fn protocol(&self) -> Protocol {
        Protocol::Torrent
    }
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
    /// Movie search with an explicit page. Implementations that cannot page
    /// ignore it.
    async fn search_movie_page(
        &self,
        caps: &Caps,
        query: &MovieQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let _ = page;
        self.search_movie(caps, query).await
    }
    /// TV search with an explicit page.
    async fn search_tv_page(
        &self,
        caps: &Caps,
        query: &TvQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let _ = page;
        self.search_tv(caps, query).await
    }
    /// Text search with an explicit page.
    async fn search_text_page(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        let _ = page;
        self.search_text(caps, query, category_ids).await
    }
    /// The newest releases, for RSS sync, starting `offset` results into the
    /// feed when the caps describe a page size. Without limits `offset` is
    /// ignored and the first page is returned.
    async fn latest(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError>;
    /// The newest releases with an explicit upstream mode and page.
    async fn latest_page(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        page: PageRequest,
        mode: FeedMode,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        let _ = (page.limit, mode);
        self.latest(caps, category_ids, page.offset).await
    }
    /// Downloads the release file, or the release's HTTP download address.
    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError>;
    /// Downloads the release file and also reports a redirect to a magnet
    /// link. Implementations without a magnet redirect return the file from
    /// [`Indexer::download`].
    async fn download_release(
        &self,
        release: &IndexerRelease,
    ) -> Result<DownloadedRelease, IndexerError> {
        self.download(release).await.map(DownloadedRelease::File)
    }
    /// Reads `caps` and asks for one item, so a key refused only by search is
    /// found too.
    async fn test(&self) -> Result<Caps, IndexerError>;
}

/// Adds `limit` and `offset` to a query. A requested limit is clamped to the
/// caps maximum; without one the caps page size is used. The first page sends
/// no `offset`, and caps without limits send neither.
pub(crate) fn append_page(
    params: &mut Vec<(&'static str, String)>,
    caps: &Caps,
    page: PageRequest,
) {
    let max = caps.limits_max.filter(|limit| *limit > 0);
    let limit = match page.limit {
        Some(requested) if requested > 0 => Some(max.map_or(requested, |max| requested.min(max))),
        Some(_) => return,
        None => caps.page_size(),
    };
    let Some(limit) = limit else {
        return;
    };
    params.push(("limit", limit.to_string()));
    if page.offset > 0 {
        params.push(("offset", page.offset.to_string()));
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
    /// Builds a Torznab indexer with the shared HTTP client and request pacer.
    pub fn new(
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

    /// Sets the request timeout for every request of this indexer (issue #724).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.client = self.client.with_timeout(timeout);
        self
    }
}

#[async_trait]
impl Indexer for TorznabIndexer {
    fn protocol(&self) -> Protocol {
        Protocol::Torrent
    }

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

    async fn search_movie_page(
        &self,
        caps: &Caps,
        query: &MovieQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_movie_page(caps, query, page)
            .await
            .map(releases_from_torznab)
    }

    async fn search_tv_page(
        &self,
        caps: &Caps,
        query: &TvQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_tv_page(caps, query, page)
            .await
            .map(releases_from_torznab)
    }

    async fn search_text_page(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_text_page(caps, query, category_ids, page)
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

    async fn latest_page(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        page: PageRequest,
        mode: FeedMode,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        self.client
            .latest_page(caps, category_ids, page, mode)
            .await
            .map(|page| FeedPage {
                releases: releases_from_torznab(page.releases),
                item_count: page.item_count,
            })
    }

    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        self.client.download(download_url(release)?).await
    }

    async fn download_release(
        &self,
        release: &IndexerRelease,
    ) -> Result<DownloadedRelease, IndexerError> {
        self.client.download_release(download_url(release)?).await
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
    /// Builds a Newznab indexer with the shared HTTP client and request pacer.
    pub fn new(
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

    /// Sets the request timeout for every request of this indexer (issue #724).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.client = self.client.with_timeout(timeout);
        self
    }
}

#[async_trait]
impl Indexer for NewznabIndexer {
    fn protocol(&self) -> Protocol {
        Protocol::Usenet
    }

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

    async fn search_movie_page(
        &self,
        caps: &Caps,
        query: &MovieQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_movie_page(caps, query, page)
            .await
            .map(releases_from_newznab)
    }

    async fn search_tv_page(
        &self,
        caps: &Caps,
        query: &TvQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_tv_page(caps, query, page)
            .await
            .map(releases_from_newznab)
    }

    async fn search_text_page(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.client
            .search_text_page(caps, query, category_ids, page)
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

    async fn latest_page(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        page: PageRequest,
        mode: FeedMode,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        self.client
            .rss_page(caps, category_ids, page, mode)
            .await
            .map(|page| FeedPage {
                releases: releases_from_newznab(page.releases),
                item_count: page.item_count,
            })
    }

    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        self.client.download(download_url(release)?).await
    }

    async fn download_release(
        &self,
        release: &IndexerRelease,
    ) -> Result<DownloadedRelease, IndexerError> {
        self.client.download_release(download_url(release)?).await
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
    timeout: Option<Duration>,
}

impl IndexerHttp {
    pub(crate) fn new(http: OutboundClient, base_url: &str, api_key: &str) -> Self {
        Self {
            http,
            base_url: base_url.to_owned(),
            api_key: api_key.to_owned(),
            min_delay: Duration::ZERO,
            pacer: RequestPacer::default(),
            timeout: None,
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

    /// Sets the request timeout for every request made through this client
    /// (issue #724). Without it the HTTP client's default bound applies.
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    fn scrub(&self, text: String) -> String {
        scrub_download_text(&text, &self.base_url, &self.api_key)
    }

    fn scrub_download(&self, text: String, url: &str) -> String {
        scrub_download_text(&text, url, &self.api_key)
    }

    fn unavailable(&self, error: reqwest::Error) -> String {
        // `without_url`: the URL carries the API key.
        self.scrub(error.without_url().to_string())
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, HttpFailure> {
        let request = match self.timeout {
            Some(timeout) => request.timeout(timeout),
            None => request,
        };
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
        url: Option<&str>,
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
        let raw = root.attribute("description").unwrap_or_default().to_owned();
        let description = match url {
            Some(url) => self.scrub_download(raw, url),
            None => self.scrub(raw),
        };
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
        if let Some(failure) = self.error_element(&body, status, retry_after, None) {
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
        match self.download_file(url).await? {
            DownloadedRelease::File(bytes) => Ok(bytes),
            DownloadedRelease::Magnet(_) => Err(HttpFailure::Unavailable(
                "the indexer redirected the download to a magnet link".to_owned(),
            )),
        }
    }

    /// Fetches a release file through this client's proxy and pacer. A
    /// redirect to a magnet link is returned as [`DownloadedRelease::Magnet`].
    /// Redirects may cross hosts under the download policy in
    /// [`crate::http::OutboundClient::download_request`]. Bodies are capped at
    /// [`MAX_RESPONSE_BYTES`] before buffering.
    pub(crate) async fn download_file(&self, url: &str) -> Result<DownloadedRelease, HttpFailure> {
        let request = self
            .http
            .download_request(Method::GET, url)
            .map_err(HttpFailure::Url)?;
        let response = self.send(request).await?;
        let status = response.status();
        let retry_after = crate::http::retry_after(response.headers());
        if status.is_redirection() {
            if let Some(magnet) = redirect_magnet(&response) {
                return Ok(DownloadedRelease::Magnet(magnet));
            }
            return Err(HttpFailure::HttpStatus {
                status: status.as_u16(),
                description: "the indexer redirected the download to another address".to_owned(),
                retry_after,
            });
        }
        match status {
            StatusCode::TOO_MANY_REQUESTS => Err(HttpFailure::RateLimited { retry_after }),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(HttpFailure::ApiKey),
            status if status.is_success() => {
                let body = self.read_capped(response).await?;
                if let Ok(text) = std::str::from_utf8(&body)
                    && let Some(failure) = self.error_element(text, status, retry_after, Some(url))
                {
                    return Err(failure);
                }
                Ok(DownloadedRelease::File(body))
            }
            status => {
                // Only a small prefix is needed to classify an error element.
                // The rest of a large error body is dropped, and a huge 5xx
                // answer still reports its HTTP status.
                let prefix = self.read_prefix(response, ERROR_PREFIX_BYTES).await?;
                let text = String::from_utf8_lossy(&prefix);
                if let Some(failure) = self.error_element(&text, status, retry_after, Some(url)) {
                    return Err(failure);
                }
                let scrubbed = self.scrub_download(text.into_owned(), url);
                Err(HttpFailure::HttpStatus {
                    status: status.as_u16(),
                    description: snippet(&scrubbed),
                    retry_after,
                })
            }
        }
    }

    async fn read_prefix(
        &self,
        mut response: Response,
        limit: usize,
    ) -> Result<Vec<u8>, HttpFailure> {
        let mut body = Vec::new();
        while body.len() < limit {
            let chunk = response
                .chunk()
                .await
                .map_err(|error| HttpFailure::Unavailable(self.unavailable(error)))?;
            let Some(chunk) = chunk else {
                break;
            };
            let take = chunk.len().min(limit - body.len());
            body.extend_from_slice(&chunk[..take]);
        }
        Ok(body)
    }

    async fn read_capped(&self, mut response: Response) -> Result<Vec<u8>, HttpFailure> {
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(HttpFailure::Unavailable(format!(
                "the answer is larger than {} MiB",
                MAX_RESPONSE_BYTES / (1024 * 1024)
            )));
        }
        let mut body = Vec::new();
        loop {
            let chunk = response
                .chunk()
                .await
                .map_err(|error| HttpFailure::Unavailable(self.unavailable(error)))?;
            let Some(chunk) = chunk else {
                return Ok(body);
            };
            if body
                .len()
                .checked_add(chunk.len())
                .is_none_or(|length| length > MAX_RESPONSE_BYTES)
            {
                return Err(HttpFailure::Unavailable(format!(
                    "the answer is larger than {} MiB",
                    MAX_RESPONSE_BYTES / (1024 * 1024)
                )));
            }
            body.extend_from_slice(&chunk);
        }
    }
}

/// The bytes of a non-2xx download body inspected for an error element.
const ERROR_PREFIX_BYTES: usize = 8 * 1024;

/// Replaces the API key, its form-encoded form, `url`'s origin, host,
/// credentials and every query value with `[redacted]`. Error bodies and
/// descriptions can echo any of them, and a tracker passkey in the download
/// address must not reach logs or a 502 detail.
pub fn scrub_download_text(text: &str, url: &str, api_key: &str) -> String {
    let mut secrets: Vec<String> = Vec::new();
    let mut add = |secret: &str| {
        if !secret.is_empty() {
            secrets.push(secret.to_owned());
        }
    };
    add(api_key);
    if !api_key.is_empty() {
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("k", api_key)
            .finish();
        if let Some(encoded) = encoded.strip_prefix("k=") {
            add(encoded);
        }
        let encoded: String = url::form_urlencoded::byte_serialize(api_key.as_bytes()).collect();
        add(&encoded);
        add(&percent_encode(api_key, true));
        add(&percent_encode(api_key, false));
    }
    if let Ok(parsed) = Url::parse(url) {
        add(parsed.as_str());
        let origin = parsed.origin().ascii_serialization();
        if origin != "null" {
            add(&origin);
        }
        if let Some(host) = parsed.host_str() {
            add(host);
            if let Some(port) = parsed.port() {
                add(&format!("{host}:{port}"));
            }
        }
        if !parsed.username().is_empty() {
            add(parsed.username());
        }
        if let Some(password) = parsed.password() {
            add(password);
        }
        if let Some(query) = parsed.query() {
            for pair in query.split('&') {
                let value = pair.split_once('=').map_or(pair, |(_, value)| value);
                add(value);
            }
        }
        for (_, value) in parsed.query_pairs() {
            add(&value);
        }
    }
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
    let mut redacted = text.to_owned();
    for secret in &secrets {
        redacted = redacted.replace(secret.as_str(), "[redacted]");
    }
    redacted
}

fn percent_encode(text: &str, upper: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let high = char::from(HEX[usize::from(byte >> 4)]);
            let low = char::from(HEX[usize::from(byte & 0x0f)]);
            encoded.push('%');
            if upper {
                encoded.push(high.to_ascii_uppercase());
                encoded.push(low.to_ascii_uppercase());
            } else {
                encoded.push(high);
                encoded.push(low);
            }
        }
    }
    encoded
}

fn redirect_magnet(response: &Response) -> Option<String> {
    let location = response.headers().get(LOCATION)?.to_str().ok()?.trim();
    (Url::parse(location).ok()?.scheme() == "magnet").then(|| location.to_owned())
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
