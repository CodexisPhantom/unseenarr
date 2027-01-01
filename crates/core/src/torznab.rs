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
use roxmltree::{Document, Node};

use crate::http::{OutboundClient, RequestPacer};
use crate::indexer::{
    DownloadedRelease, FeedMode, FeedPage, INDEXER_FLAG_FREELEECH, IndexerHttp, PageRequest,
    append_page,
};

pub use crate::indexer::{
    Caps, Category, IndexerError as TorznabError, MovieQuery, SearchMode, TvQuery,
};

#[cfg(test)]
use crate::http::UrlError;

/// One result item.
#[derive(Debug, Clone, PartialEq)]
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
    /// Tracker minimum ratio from `minimumratio`, when the feed states one.
    pub minimum_ratio: Option<f64>,
    /// Tracker minimum seed time in seconds from `minimumseedtime`, when the
    /// feed states one.
    pub minimum_seed_time_seconds: Option<i64>,
}

pub struct TorznabClient {
    http: IndexerHttp,
}

// No derive: the key must not reach a log line.
impl fmt::Debug for TorznabClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TorznabClient")
            .field("base_url", &self.http.base_url())
            .finish_non_exhaustive()
    }
}

type Params = Vec<(&'static str, String)>;

fn not_torznab() -> TorznabError {
    TorznabError::Unavailable("the address does not answer like a Torznab indexer".to_owned())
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
    Some(TorznabError::from_error_element(
        code,
        root.attribute("description").unwrap_or_default().to_owned(),
        retry_after,
        false,
    ))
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
    let limits = root.children().find(|n| n.has_tag_name("limits"));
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
        music_search: searching
            .and_then(|s| mode(s, "music-search").or_else(|| mode(s, "audio-search"))),
        book_search: searching.and_then(|s| mode(s, "book-search")),
        limits_max: limits.and_then(|n| n.attribute("max")?.parse().ok()),
        limits_default: limits.and_then(|n| n.attribute("default")?.parse().ok()),
        retention_days: None,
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
        flags.push(INDEXER_FLAG_FREELEECH);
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
    let ratio = |name: &str| {
        attrs(item, name)
            .find_map(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    let seconds = |name: &str| {
        attrs(item, name).find_map(|value| {
            let text = value.trim();
            text.parse::<i64>().ok().or_else(|| {
                text.parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .map(|value| value as i64)
            })
        })
    };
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
        minimum_ratio: ratio("minimumratio"),
        minimum_seed_time_seconds: seconds("minimumseedtime").filter(|seconds| *seconds >= 0),
        title,
    })
}

/// Parses a search or feed answer. An item without a title or without any
/// download address is skipped, because it cannot be grabbed. Repeated GUIDs
/// keep the first item and drop the later copies.
pub fn parse_feed(xml: &str) -> Result<Vec<Release>, TorznabError> {
    parse_feed_page(xml).map(|page| page.releases)
}

/// [`parse_feed`] with the number of raw `<item>` elements the page held.
pub fn parse_feed_page(xml: &str) -> Result<FeedPage<Release>, TorznabError> {
    let document = parse_document(xml)?;
    let root = document.root_element();
    if let Some(error) = error_element(root, None) {
        return Err(error);
    }
    if root.tag_name().name() != "rss" {
        return Err(not_torznab());
    }
    let item_count = root
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .count();
    let mut seen = HashSet::new();
    let releases = root
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .filter_map(release)
        .filter(|item| seen.insert(item.guid.clone()))
        .collect();
    Ok(FeedPage {
        releases,
        item_count: u32::try_from(item_count).unwrap_or(u32::MAX),
    })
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

/// The query parameters of a plain text search (`t=search`), from `caps`.
pub fn text_params(caps: &Caps, query: &str, category_ids: &[i32]) -> Result<Params, TorznabError> {
    let text = query.trim();
    if text.is_empty() {
        return Err(TorznabError::Unsupported(
            "the search text must not be empty".to_owned(),
        ));
    }
    let supports_text = caps.search.as_ref().is_some_and(|mode| mode.supports("q"));
    if !supports_text {
        return Err(TorznabError::Unsupported(
            "the indexer does not support text search".to_owned(),
        ));
    }
    let mut params: Params = vec![("t", "search".to_owned()), ("q", text.to_owned())];
    params.extend(categories(category_ids));
    Ok(params)
}

/// The query parameters of the latest-releases feed: a movie search without
/// a query, or a plain search when the indexer has no movie mode.
pub fn feed_params(caps: &Caps, category_ids: &[i32]) -> Result<Params, TorznabError> {
    feed_params_for(caps, category_ids, FeedMode::Auto)
}

/// The query parameters of the latest-releases feed for an explicit mode.
/// A requested mode the indexer does not advertise falls back to the plain
/// search when it has one.
pub fn feed_params_for(
    caps: &Caps,
    category_ids: &[i32],
    mode: FeedMode,
) -> Result<Params, TorznabError> {
    let missing = || TorznabError::Unsupported("the indexer advertises no search".to_owned());
    let search = || caps.search.as_ref().map(|_| "search").ok_or_else(missing);
    let function = match mode {
        FeedMode::Auto => match (&caps.movie_search, &caps.search) {
            (Some(_), _) => "movie",
            (None, Some(_)) => "search",
            (None, None) => return Err(missing()),
        },
        FeedMode::Movie if caps.movie_search.is_some() => "movie",
        FeedMode::Tv if caps.tv_search.is_some() => "tvsearch",
        FeedMode::Music if caps.music_search.is_some() => "music",
        FeedMode::Book if caps.book_search.is_some() => "book",
        FeedMode::Search => search()?,
        FeedMode::Movie | FeedMode::Tv | FeedMode::Music | FeedMode::Book => search()?,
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
            http: IndexerHttp::new(http, base_url, api_key),
        }
    }

    /// Sets the minimum delay between requests made through this client.
    /// `pacer` shares the last request time with the other clients for the
    /// same indexer (issue #336), so caps, search and RSS calls are spaced.
    pub fn with_min_delay(mut self, delay: Duration, pacer: RequestPacer) -> Self {
        self.http = self.http.with_min_delay(delay, pacer);
        self
    }

    /// Sets the request timeout for every request made through this client.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.with_timeout(timeout);
        self
    }

    async fn get(&self, params: &[(&'static str, String)]) -> Result<String, TorznabError> {
        self.http
            .get(params)
            .await
            .map_err(|failure| TorznabError::from_http(failure, false))
    }

    pub async fn caps(&self) -> Result<Caps, TorznabError> {
        parse_caps(&self.get(&[("t", "caps".to_owned())]).await?)
    }

    pub async fn search_movie(
        &self,
        caps: &Caps,
        query: &MovieQuery,
    ) -> Result<Vec<Release>, TorznabError> {
        self.search_movie_page(caps, query, PageRequest::default())
            .await
    }

    /// Movie search with an explicit limit and offset.
    pub async fn search_movie_page(
        &self,
        caps: &Caps,
        query: &MovieQuery,
        page: PageRequest,
    ) -> Result<Vec<Release>, TorznabError> {
        if page.limit == Some(0) {
            return Ok(Vec::new());
        }
        let mut params = movie_params(caps, query)?;
        append_page(&mut params, caps, page);
        parse_feed(&self.get(&params).await?)
    }

    pub async fn search_tv(
        &self,
        caps: &Caps,
        query: &TvQuery,
    ) -> Result<Vec<Release>, TorznabError> {
        self.search_tv_page(caps, query, PageRequest::default())
            .await
    }

    /// TV search with an explicit limit and offset.
    pub async fn search_tv_page(
        &self,
        caps: &Caps,
        query: &TvQuery,
        page: PageRequest,
    ) -> Result<Vec<Release>, TorznabError> {
        if page.limit == Some(0) {
            return Ok(Vec::new());
        }
        let mut params = tv_params(caps, query)?;
        append_page(&mut params, caps, page);
        parse_feed(&self.get(&params).await?)
    }

    /// Searches every category for `query` with the plain search mode.
    pub async fn search_text(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
    ) -> Result<Vec<Release>, TorznabError> {
        self.search_text_page(caps, query, category_ids, PageRequest::default())
            .await
    }

    /// Text search with an explicit limit and offset.
    pub async fn search_text_page(
        &self,
        caps: &Caps,
        query: &str,
        category_ids: &[i32],
        page: PageRequest,
    ) -> Result<Vec<Release>, TorznabError> {
        if page.limit == Some(0) {
            return Ok(Vec::new());
        }
        let mut params = text_params(caps, query, category_ids)?;
        append_page(&mut params, caps, page);
        parse_feed(&self.get(&params).await?)
    }

    /// The newest releases, for RSS sync, starting `offset` results into the
    /// feed when the caps describe a page size.
    pub async fn latest(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<Release>, TorznabError> {
        self.latest_page(
            caps,
            category_ids,
            PageRequest {
                limit: None,
                offset,
            },
            FeedMode::Auto,
        )
        .await
    }

    /// The newest releases for an explicit mode and page.
    pub async fn latest_page(
        &self,
        caps: &Caps,
        category_ids: &[i32],
        page: PageRequest,
        mode: FeedMode,
    ) -> Result<FeedPage<Release>, TorznabError> {
        if page.limit == Some(0) {
            return Ok(FeedPage {
                releases: Vec::new(),
                item_count: 0,
            });
        }
        let mut params = feed_params_for(caps, category_ids, mode)?;
        append_page(&mut params, caps, page);
        parse_feed_page(&self.get(&params).await?)
    }

    /// Fetches the file at a release download address through this client's
    /// proxy and pacer.
    pub async fn download(&self, url: &str) -> Result<Vec<u8>, TorznabError> {
        self.http
            .get_file(url)
            .await
            .map_err(|failure| TorznabError::from_http(failure, false))
    }

    /// Fetches the file at a release download address, including a redirect
    /// to a magnet link.
    pub async fn download_release(&self, url: &str) -> Result<DownloadedRelease, TorznabError> {
        self.http
            .download_file(url)
            .await
            .map_err(|failure| TorznabError::from_http(failure, false))
    }

    /// Reads `caps` and then asks for the feed with `limit=1`, because some
    /// indexers answer `caps` without a key but refuse a search. Returns the
    /// caps.
    pub async fn test(&self) -> Result<Caps, TorznabError> {
        let caps = self.caps().await?;
        let mut params = feed_params(&caps, &[])?;
        params.push(("limit", "1".to_owned()));
        parse_feed(&self.get(&params).await?)?;
        Ok(caps)
    }
}

#[cfg(test)]
mod tests;
