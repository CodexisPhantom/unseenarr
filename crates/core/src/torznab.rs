//! The Torznab client (docs/08-integrations.md): `t=caps`, movie search,
//! TV search, text search and the latest-releases feed.
//!
//! Use only the search modes and parameters that `caps` advertises. A movie
//! is searched by IMDb or TMDB id when the indexer supports one of them,
//! otherwise by text. The API key travels in the `apikey` query parameter, so
//! no error text may carry the request URL.

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Method;
use reqwest::StatusCode;
use roxmltree::{Document, Node};

use crate::http::{OutboundClient, RequestPacer, UrlError};

#[derive(Debug, PartialEq, Eq)]
pub enum TorznabError {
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
    /// HTTP 429, or an `<error>` element with code 429. The caller backs
    /// off for `retry_after`, when the indexer said how long.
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
    /// No answer, or an answer that is not Torznab.
    Unavailable(String),
}

impl fmt::Display for TorznabError {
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

impl std::error::Error for TorznabError {}

impl From<UrlError> for TorznabError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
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
    /// Categories and sub-categories in one list.
    pub categories: Vec<Category>,
}

/// One result item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub title: String,
    pub guid: String,
    pub size: Option<u64>,
    /// The `.torrent` file address (enclosure, else `<link>`).
    pub download_url: Option<String>,
    pub magnet_url: Option<String>,
    /// Lower case hex.
    pub info_hash: Option<String>,
    pub seeders: Option<u32>,
    pub peers: Option<u32>,
    pub published: Option<DateTime<Utc>>,
    pub categories: Vec<u32>,
    /// Radarr indexer flags (`G_Freeleech` is 1, `G_Internal` is 32),
    /// derived from the volume factors and tags in the feed.
    pub indexer_flags: Vec<i32>,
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
    /// Torznab category ids; empty searches every category.
    pub categories: Vec<i32>,
}

/// What to look for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MovieQuery {
    pub tmdb_id: Option<i32>,
    /// With or without the `tt` prefix.
    pub imdb_id: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    /// Torznab category ids; empty searches every category.
    pub categories: Vec<i32>,
}

pub struct TorznabClient {
    http: OutboundClient,
    base_url: String,
    api_key: String,
    min_delay: Duration,
    pacer: RequestPacer,
}

// No derive: the key must not reach a log line.
impl fmt::Debug for TorznabClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TorznabClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

type Params = Vec<(&'static str, String)>;

fn unavailable(error: reqwest::Error) -> TorznabError {
    // `without_url`: the URL carries the API key.
    TorznabError::Unavailable(error.without_url().to_string())
}

fn not_torznab() -> TorznabError {
    TorznabError::Unavailable("the address does not answer like a Torznab indexer".to_owned())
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

/// The error of an `<error code= description=/>` document. `retry_after`
/// is the response header, when the answer came over HTTP.
fn error_element(root: Node, retry_after: Option<Duration>) -> Option<TorznabError> {
    if root.tag_name().name() != "error" {
        return None;
    }
    let code = root
        .attribute("code")
        .and_then(|code| code.parse().ok())
        .unwrap_or(900);
    Some(match code {
        100..110 => TorznabError::ApiKey,
        429 => TorznabError::RateLimited { retry_after },
        _ => TorznabError::Indexer {
            code,
            description: root.attribute("description").unwrap_or_default().to_owned(),
            retry_after,
        },
    })
}

fn parse_document(xml: &str) -> Result<Document<'_>, TorznabError> {
    Document::parse(xml).map_err(|_| not_torznab())
}

fn mode(searching: Node, name: &str) -> Option<SearchMode> {
    let node = searching.children().find(|n| n.has_tag_name(name))?;
    if node.attribute("available") != Some("yes") {
        return None;
    }
    Some(SearchMode {
        params: node
            .attribute("supportedParams")
            .unwrap_or_default()
            .split(',')
            .map(|param| param.trim().to_owned())
            .filter(|param| !param.is_empty())
            .collect(),
    })
}

/// Parses a `t=caps` answer.
pub fn parse_caps(xml: &str) -> Result<Caps, TorznabError> {
    let document = parse_document(xml)?;
    let root = document.root_element();
    if let Some(error) = error_element(root, None) {
        return Err(error);
    }
    if root.tag_name().name() != "caps" {
        return Err(not_torznab());
    }
    let searching = root.children().find(|n| n.has_tag_name("searching"));
    let categories = root
        .descendants()
        .filter(|n| n.has_tag_name("category") || n.has_tag_name("subcat"))
        .filter_map(|n| {
            Some(Category {
                id: n.attribute("id")?.parse().ok()?,
                name: n.attribute("name")?.to_owned(),
            })
        })
        .collect();
    Ok(Caps {
        search: searching.and_then(|s| mode(s, "search")),
        movie_search: searching.and_then(|s| mode(s, "movie-search")),
        tv_search: searching.and_then(|s| mode(s, "tv-search")),
        categories,
    })
}

fn text(item: Node, name: &str) -> Option<String> {
    item.children()
        .find(|n| n.has_tag_name(name))
        .and_then(|n| n.text())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// `<torznab:attr name= value=/>` values for one name; the namespace prefix
/// does not matter, so `newznab:attr` reads the same.
fn attrs<'a>(item: Node<'a, 'a>, name: &'a str) -> impl Iterator<Item = &'a str> {
    item.children()
        .filter(|n| n.has_tag_name("attr") && n.attribute("name") == Some(name))
        .filter_map(|n| n.attribute("value"))
}

/// Radarr `IndexerFlags` values this parser can produce. A custom
/// format's `IndexerFlagSpecification` carries one of these numbers.
const FLAG_FREELEECH: i32 = 1;
const FLAG_HALFLEECH: i32 = 2;
const FLAG_DOUBLE_UPLOAD: i32 = 4;
const FLAG_INTERNAL: i32 = 32;
const FLAG_SCENE: i32 = 128;
const FLAG_FREELEECH_75: i32 = 256;
const FLAG_FREELEECH_25: i32 = 512;

/// One volume factor attribute as a float. A missing or unreadable factor
/// counts as 1, which names no flag.
fn volume_factor(item: Node, name: &str) -> f64 {
    attrs(item, name)
        .next()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(1.0)
}

/// The indexer flags of one feed item, from its `downloadvolumefactor`,
/// `uploadvolumefactor` and `tag` attributes, as Radarr derives them: a
/// download factor of 0 is freeleech, 0.25 is 75 percent free, 0.5 is
/// halfleech and 0.75 is 25 percent free; an upload factor of 2 is double
/// upload; the tags `internal` and `scene` name those flags.
fn indexer_flags(item: Node) -> Vec<i32> {
    let mut flags = Vec::new();
    let download = volume_factor(item, "downloadvolumefactor");
    if download == 0.0 {
        flags.push(FLAG_FREELEECH);
    } else if download == 0.25 {
        flags.push(FLAG_FREELEECH_75);
    } else if download == 0.5 {
        flags.push(FLAG_HALFLEECH);
    } else if download == 0.75 {
        flags.push(FLAG_FREELEECH_25);
    }
    if volume_factor(item, "uploadvolumefactor") == 2.0 {
        flags.push(FLAG_DOUBLE_UPLOAD);
    }
    if attrs(item, "tag").any(|tag| tag.trim().eq_ignore_ascii_case("internal")) {
        flags.push(FLAG_INTERNAL);
    }
    if attrs(item, "tag").any(|tag| tag.trim().eq_ignore_ascii_case("scene")) {
        flags.push(FLAG_SCENE);
    }
    flags
}

fn release(item: Node) -> Option<Release> {
    let title = text(item, "title")?;
    let enclosure = item
        .children()
        .find(|n| n.has_tag_name("enclosure"))
        .and_then(|n| n.attribute("url"))
        .map(str::to_owned);
    let link = text(item, "link");
    let mut magnet_url = attrs(item, "magneturl").next().map(str::to_owned);
    let mut download_url = None;
    // A magnet may sit in the enclosure or the link instead of the attribute.
    for url in [enclosure, link].into_iter().flatten() {
        if url.starts_with("magnet:") {
            magnet_url.get_or_insert(url);
        } else if download_url.is_none() {
            download_url = Some(url);
        }
    }
    if download_url.is_none() && magnet_url.is_none() {
        return None;
    }
    let number = |name: &str| attrs(item, name).next().and_then(|v| v.parse::<u64>().ok());
    let mut categories: Vec<u32> = attrs(item, "category")
        .filter_map(|v| v.parse().ok())
        .collect();
    if categories.is_empty() {
        categories = item
            .children()
            .filter(|n| n.has_tag_name("category"))
            .filter_map(|n| n.text()?.trim().parse().ok())
            .collect();
    }
    Some(Release {
        guid: text(item, "guid").unwrap_or_else(|| title.clone()),
        size: text(item, "size")
            .and_then(|size| size.parse().ok())
            .or_else(|| number("size"))
            .or_else(|| {
                item.children()
                    .find(|n| n.has_tag_name("enclosure"))
                    .and_then(|n| n.attribute("length")?.parse().ok())
            }),
        info_hash: attrs(item, "infohash")
            .next()
            .map(str::to_ascii_lowercase)
            .filter(|hash| !hash.is_empty()),
        seeders: number("seeders").and_then(|n| u32::try_from(n).ok()),
        peers: number("peers").and_then(|n| u32::try_from(n).ok()),
        published: text(item, "pubDate")
            .and_then(|date| DateTime::parse_from_rfc2822(&date).ok())
            .map(|date| date.with_timezone(&Utc)),
        categories,
        download_url,
        magnet_url,
        indexer_flags: indexer_flags(item),
        title,
    })
}

/// Parses a search or feed answer. An item without a title or without any
/// download address is skipped, because it cannot be grabbed. Repeated GUIDs
/// keep the first item and drop the later copies.
pub fn parse_feed(xml: &str) -> Result<Vec<Release>, TorznabError> {
    let document = parse_document(xml)?;
    let root = document.root_element();
    if let Some(error) = error_element(root, None) {
        return Err(error);
    }
    if root.tag_name().name() != "rss" {
        return Err(not_torznab());
    }
    let mut seen = HashSet::new();
    Ok(root
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .filter_map(release)
        .filter(|item| seen.insert(item.guid.clone()))
        .collect())
}

/// The first of IMDb and TMDB id that the query has and the mode supports.
fn id_param(mode: &SearchMode, query: &MovieQuery) -> Option<(&'static str, String)> {
    let imdb = query
        .imdb_id
        .as_deref()
        .map(|id| id.trim_start_matches("tt"))
        .filter(|id| !id.is_empty() && mode.supports("imdbid"));
    if let Some(id) = imdb {
        return Some(("imdbid", id.to_owned()));
    }
    query
        .tmdb_id
        .filter(|_| mode.supports("tmdbid"))
        .map(|id| ("tmdbid", id.to_string()))
}

fn categories(ids: &[i32]) -> Option<(&'static str, String)> {
    (!ids.is_empty()).then(|| {
        let ids: Vec<String> = ids.iter().map(i32::to_string).collect();
        ("cat", ids.join(","))
    })
}

/// The query parameters of a movie search, from what `caps` advertises.
pub fn movie_params(caps: &Caps, query: &MovieQuery) -> Result<Params, TorznabError> {
    let mut params: Params = Vec::new();
    let title = query.title.trim();
    if let Some(mode) = &caps.movie_search {
        if let Some(id) = id_param(mode, query) {
            params.push(("t", "movie".to_owned()));
            params.push(id);
        } else if mode.supports("q") && !title.is_empty() {
            params.push(("t", "movie".to_owned()));
            params.push(("q", title.to_owned()));
            if let Some(year) = query.year.filter(|_| mode.supports("year")) {
                params.push(("year", year.to_string()));
            }
        }
    }
    if params.is_empty() {
        let supports_text = caps.search.as_ref().is_some_and(|mode| mode.supports("q"));
        if !supports_text || title.is_empty() {
            return Err(TorznabError::Unsupported(
                "the indexer cannot search for this movie".to_owned(),
            ));
        }
        let text = match query.year {
            Some(year) => format!("{title} {year}"),
            None => title.to_owned(),
        };
        params.push(("t", "search".to_owned()));
        params.push(("q", text));
    }
    params.extend(categories(&query.categories));
    Ok(params)
}

/// The first TV id that the query has and the mode supports. TVDB is the
/// numbering Torznab TV search is built on, so it wins over IMDb and TMDB.
fn tv_id_param(mode: &SearchMode, query: &TvQuery) -> Option<(&'static str, String)> {
    if let Some(id) = query.tvdb_id.filter(|_| mode.supports("tvdbid")) {
        return Some(("tvdbid", id.to_string()));
    }
    let imdb = query
        .imdb_id
        .as_deref()
        .map(|id| id.trim_start_matches("tt"))
        .filter(|id| !id.is_empty() && mode.supports("imdbid"));
    if let Some(id) = imdb {
        return Some(("imdbid", id.to_owned()));
    }
    query
        .tmdb_id
        .filter(|_| mode.supports("tmdbid"))
        .map(|id| ("tmdbid", id.to_string()))
}

/// The text a plain search carries for a TV query: the title with the
/// `SxxExx` (or `Sxx`) token appended, so a text-only indexer can still
/// narrow to the episode or season.
fn tv_text(query: &TvQuery) -> String {
    let title = query.title.trim();
    match (query.season, query.episode) {
        (Some(season), Some(episode)) => format!("{title} S{season:02}E{episode:02}"),
        (Some(season), None) => format!("{title} S{season:02}"),
        _ => title.to_owned(),
    }
}

/// The query parameters of a TV search, from what `caps` advertises. An
/// episode search sends `season` and `ep` when the mode supports them; a
/// season search sends only `season`. Without a TV mode the plain text
/// search carries the numbering in the query text.
pub fn tv_params(caps: &Caps, query: &TvQuery) -> Result<Params, TorznabError> {
    let title = query.title.trim();
    let mut params: Params = Vec::new();
    if let Some(mode) = &caps.tv_search {
        let by_id = tv_id_param(mode, query);
        let by_text = mode.supports("q") && !title.is_empty();
        if by_id.is_some() || by_text {
            params.push(("t", "tvsearch".to_owned()));
            if let Some(id) = by_id {
                params.push(id);
            } else if mode.supports("season") || mode.supports("ep") {
                params.push(("q", title.to_owned()));
            } else {
                // No numbering parameters: the text carries them instead.
                params.push(("q", tv_text(query)));
            }
            if let Some(season) = query.season.filter(|_| mode.supports("season")) {
                params.push(("season", season.to_string()));
            }
            if let Some(episode) = query.episode.filter(|_| mode.supports("ep")) {
                params.push(("ep", episode.to_string()));
            }
        }
    }
    if params.is_empty() {
        let supports_text = caps.search.as_ref().is_some_and(|mode| mode.supports("q"));
        if !supports_text || title.is_empty() {
            return Err(TorznabError::Unsupported(
                "the indexer cannot search for this show".to_owned(),
            ));
        }
        params.push(("t", "search".to_owned()));
        params.push(("q", tv_text(query)));
    }
    params.extend(categories(&query.categories));
    Ok(params)
}

/// The query parameters of the latest-releases feed: a movie search without
/// a query, or a plain search when the indexer has no movie mode.
pub fn feed_params(caps: &Caps, category_ids: &[i32]) -> Result<Params, TorznabError> {
    let function = match (&caps.movie_search, &caps.search) {
        (Some(_), _) => "movie",
        (None, Some(_)) => "search",
        (None, None) => {
            return Err(TorznabError::Unsupported(
                "the indexer advertises no search".to_owned(),
            ));
        }
    };
    let mut params: Params = vec![("t", function.to_owned())];
    params.extend(categories(category_ids));
    Ok(params)
}

impl TorznabClient {
    /// `base_url` is the Torznab address, for example
    /// `http://jackett:9117/api/v2.0/indexers/all/results/torznab/`.
    pub fn new(http: OutboundClient, base_url: &str, api_key: &str) -> Self {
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
    pub fn with_min_delay(mut self, delay: Duration, pacer: RequestPacer) -> Self {
        self.min_delay = delay;
        self.pacer = pacer;
        self
    }

    /// Replaces the configured key wherever the indexer echoed it back. The key
    /// travels in the query string and indexer text is untrusted, so error text
    /// could otherwise leak the key to a caller or a log line.
    fn scrub_key(&self, error: TorznabError) -> TorznabError {
        if self.api_key.is_empty() {
            return error;
        }
        let redact = |text: String| text.replace(self.api_key.as_str(), "[redacted]");
        match error {
            TorznabError::Indexer {
                code,
                description,
                retry_after,
            } => TorznabError::Indexer {
                code,
                description: redact(description),
                retry_after,
            },
            TorznabError::HttpStatus {
                status,
                description,
                retry_after,
            } => TorznabError::HttpStatus {
                status,
                description: redact(description),
                retry_after,
            },
            TorznabError::Unavailable(reason) => TorznabError::Unavailable(redact(reason)),
            other => other,
        }
    }

    async fn get(&self, params: &[(&'static str, String)]) -> Result<String, TorznabError> {
        let request = self
            .http
            .request(Method::GET, &self.base_url)?
            .query(&[("apikey", self.api_key.as_str())])
            .query(params);
        self.pacer.wait(self.min_delay).await;
        let response = request
            .send()
            .await
            .map_err(|error| self.scrub_key(unavailable(error)))?;
        let status = response.status();
        let retry_after = crate::http::retry_after(response.headers());
        let body = response
            .text()
            .await
            .map_err(|error| self.scrub_key(unavailable(error)))?;
        // Indexers put the error element on 200 and on 4xx alike.
        if let Ok(document) = Document::parse(&body)
            && let Some(error) = error_element(document.root_element(), retry_after)
        {
            if status.is_server_error() && !matches!(&error, TorznabError::RateLimited { .. }) {
                return Err(self.scrub_key(TorznabError::HttpStatus {
                    status: status.as_u16(),
                    description: error.to_string(),
                    retry_after,
                }));
            }
            return Err(self.scrub_key(error));
        }
        match status {
            StatusCode::TOO_MANY_REQUESTS => Err(TorznabError::RateLimited { retry_after }),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(TorznabError::ApiKey),
            status if status.is_success() => Ok(body),
            status => Err(self.scrub_key(TorznabError::HttpStatus {
                status: status.as_u16(),
                description: snippet(&body),
                retry_after,
            })),
        }
    }

    pub async fn caps(&self) -> Result<Caps, TorznabError> {
        parse_caps(&self.get(&[("t", "caps".to_owned())]).await?)
            .map_err(|error| self.scrub_key(error))
    }

    pub async fn search_movie(
        &self,
        caps: &Caps,
        query: &MovieQuery,
    ) -> Result<Vec<Release>, TorznabError> {
        parse_feed(&self.get(&movie_params(caps, query)?).await?)
            .map_err(|error| self.scrub_key(error))
    }

    pub async fn search_tv(
        &self,
        caps: &Caps,
        query: &TvQuery,
    ) -> Result<Vec<Release>, TorznabError> {
        parse_feed(&self.get(&tv_params(caps, query)?).await?)
            .map_err(|error| self.scrub_key(error))
    }

    /// The newest releases, for RSS sync.
    pub async fn latest(
        &self,
        caps: &Caps,
        category_ids: &[i32],
    ) -> Result<Vec<Release>, TorznabError> {
        parse_feed(&self.get(&feed_params(caps, category_ids)?).await?)
            .map_err(|error| self.scrub_key(error))
    }

    /// Reads `caps` and then asks for the feed with `limit=1`, because some
    /// indexers answer `caps` without a key but refuse a search. Returns the
    /// caps.
    pub async fn test(&self) -> Result<Caps, TorznabError> {
        let caps = self.caps().await?;
        let mut params = feed_params(&caps, &[])?;
        params.push(("limit", "1".to_owned()));
        parse_feed(&self.get(&params).await?).map_err(|error| self.scrub_key(error))?;
        Ok(caps)
    }
}

#[cfg(test)]
mod tests;
