//! Read-only Sonarr v3 HTTP client for instance import
//! (`docs/14-compatibility.md`, section C).
//!
//! Every request sends HTTP `GET` with `X-Api-Key` through [`OutboundClient`],
//! enforcing the outbound URL and DNS check. The client exposes no write
//! methods.

use std::fmt;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::de::DeserializeOwned;
use unseenarr_core::http::{OutboundClient, UrlError, check_url};
use url::Url;

use super::dto::{
    DownloadClientResource, EpisodeResource, IndexerResource, QualityProfileResource,
    RootFolderResource, SeriesResource, SystemResource, TagResource,
};
use crate::stream::{JsonArrayStream, StreamError};

const AGENT: &str = concat!("Unseenarr/", env!("CARGO_PKG_VERSION"));
const API_KEY_HEADER: &str = "X-Api-Key";

/// Why a read-only Sonarr v3 API call failed.
#[derive(Debug, PartialEq, Eq)]
pub enum SonarrError {
    /// The URL failed the outbound check.
    Url(UrlError),
    /// Sonarr refused the API key (HTTP 401 or 403).
    Unauthorized,
    /// The endpoint was not found (HTTP 404).
    NotFound(String),
    /// Sonarr answered with an unexpected HTTP status.
    Status { status: u16, detail: String },
    /// Sonarr answered with a body that did not match the expected JSON shape.
    InvalidResponse(String),
    /// Sonarr could not be reached or the transfer failed.
    Unavailable(String),
}

impl fmt::Display for SonarrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(f, "{error}"),
            Self::Unauthorized => f.write_str("Sonarr refused the API key"),
            Self::NotFound(endpoint) => {
                write!(f, "Sonarr endpoint `{endpoint}` was not found (HTTP 404)")
            }
            Self::Status { status, detail } if detail.is_empty() => {
                write!(f, "Sonarr answered HTTP {status}")
            }
            Self::Status { status, detail } => {
                write!(f, "Sonarr answered HTTP {status}: {detail}")
            }
            Self::InvalidResponse(reason) => write!(f, "unexpected Sonarr answer: {reason}"),
            Self::Unavailable(reason) => write!(f, "Sonarr is not available: {reason}"),
        }
    }
}

impl std::error::Error for SonarrError {}

impl From<UrlError> for SonarrError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

/// Read-only client for a running Sonarr v3 instance.
///
/// Accepts a base URL with or without a URL base, trailing slash, or `/api/v3`
/// suffix (for example `http://sonarr:8989`, `http://sonarr:8989/sonarr/`, or
/// `http://sonarr:8989/sonarr/api/v3`).
#[derive(Clone)]
pub struct SonarrClient {
    http: OutboundClient,
    base_url: String,
    api_key: String,
    timeout: Option<Duration>,
}

// No derive: the API key must not reach a log line.
impl fmt::Debug for SonarrClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SonarrClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// Normalises a user-entered Sonarr URL to `<origin>[<urlBase>]/api/v3/<endpoint>`
/// after running the outbound URL check.
fn endpoint_url(base_url: &str, endpoint: &str) -> Result<String, UrlError> {
    let mut url = Url::parse(base_url.trim()).map_err(|_| UrlError::Invalid)?;
    check_url(&url)?;
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/');
    let lower = path.to_ascii_lowercase();
    let api_base = match lower.strip_suffix("/api/v3") {
        Some(prefix) => format!("{}/api/v3", &path[..prefix.len()]),
        None => format!("{path}/api/v3"),
    };
    url.set_path(&format!("{api_base}/{}", endpoint.trim_start_matches('/')));
    Ok(url.into())
}

/// The first words of an error response body, collapsed to a single line.
fn snippet(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

fn unavailable(error: reqwest::Error) -> SonarrError {
    SonarrError::Unavailable(error.without_url().to_string())
}

impl SonarrClient {
    /// Creates a read-only client targeting `base_url` with `api_key`.
    pub fn new(http: OutboundClient, base_url: &str, api_key: &str) -> Self {
        Self {
            http,
            base_url: base_url.trim().to_owned(),
            api_key: api_key.to_owned(),
            timeout: None,
        }
    }

    /// Overrides the shared client's total timeout for requests from this client.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    async fn get_response(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<reqwest::Response, SonarrError> {
        let mut url = endpoint_url(&self.base_url, endpoint)?;
        if !query.is_empty() {
            let mut parsed = Url::parse(&url).map_err(|_| UrlError::Invalid)?;
            {
                let mut pairs = parsed.query_pairs_mut();
                pairs.clear();
                for (key, value) in query {
                    pairs.append_pair(key, value);
                }
            }
            url = parsed.to_string();
        }
        let mut request = self
            .http
            .get(&url)?
            .header(API_KEY_HEADER, &self.api_key)
            .header(USER_AGENT, AGENT)
            .header(ACCEPT, "application/json");
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout);
        }
        let response = request.send().await.map_err(unavailable)?;
        match response.status() {
            status if status.is_success() => Ok(response),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SonarrError::Unauthorized),
            StatusCode::NOT_FOUND => Err(SonarrError::NotFound(endpoint.to_owned())),
            status => {
                let body = response.text().await.unwrap_or_default();
                Err(SonarrError::Status {
                    status: status.as_u16(),
                    detail: snippet(&body),
                })
            }
        }
    }

    async fn get<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T, SonarrError> {
        self.get_query(endpoint, &[]).await
    }

    async fn get_query<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<T, SonarrError> {
        let response = self.get_response(endpoint, query).await?;
        let body = response.bytes().await.map_err(unavailable)?;
        serde_json::from_slice(&body)
            .map_err(|error| SonarrError::InvalidResponse(format!("{endpoint}: {error}")))
    }

    /// `GET /api/v3/system/status`
    pub async fn system_status(&self) -> Result<SystemResource, SonarrError> {
        self.get("system/status").await
    }

    /// `GET /api/v3/series`
    pub async fn series(&self) -> Result<Vec<SeriesResource>, SonarrError> {
        self.get("series").await
    }

    /// `GET /api/v3/series` as a stream of one series per element. The import
    /// handles large libraries this way instead of collecting one Vec.
    pub async fn series_stream(&self) -> Result<SeriesStream, SonarrError> {
        let response = self.get_response("series", &[]).await?;
        Ok(SeriesStream {
            inner: JsonArrayStream::new(response),
        })
    }

    /// `GET /api/v3/episode?seriesId=<id>&includeEpisodeFile=true`: the
    /// episodes of one series, each with its episode file when it has one.
    pub async fn episodes(&self, series_id: i32) -> Result<Vec<EpisodeResource>, SonarrError> {
        let id = series_id.to_string();
        self.get_query(
            "episode",
            &[("seriesId", id.as_str()), ("includeEpisodeFile", "true")],
        )
        .await
    }

    /// `GET /api/v3/rootfolder`
    pub async fn root_folders(&self) -> Result<Vec<RootFolderResource>, SonarrError> {
        self.get("rootfolder").await
    }

    /// `GET /api/v3/qualityprofile`
    pub async fn quality_profiles(&self) -> Result<Vec<QualityProfileResource>, SonarrError> {
        self.get("qualityprofile").await
    }

    /// `GET /api/v3/tag`
    pub async fn tags(&self) -> Result<Vec<TagResource>, SonarrError> {
        self.get("tag").await
    }

    /// `GET /api/v3/indexer`
    pub async fn indexers(&self) -> Result<Vec<IndexerResource>, SonarrError> {
        self.get("indexer").await
    }

    /// `GET /api/v3/downloadclient`
    pub async fn download_clients(&self) -> Result<Vec<DownloadClientResource>, SonarrError> {
        self.get("downloadclient").await
    }
}

/// One series at a time from `GET /api/v3/series`.
pub struct SeriesStream {
    inner: JsonArrayStream<SeriesResource>,
}

impl SeriesStream {
    /// The next series, or `None` after the closing bracket.
    pub async fn next(&mut self) -> Result<Option<SeriesResource>, SonarrError> {
        self.inner.next().await.map_err(|error| match error {
            StreamError::Unavailable(reason) => SonarrError::Unavailable(reason),
            StreamError::Invalid(reason) => {
                SonarrError::InvalidResponse(format!("series: {reason}"))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::sonarr::dto::{PrivacyLevel, SeriesStatusType};

    const SYSTEM_STATUS: &str = include_str!("../../../../fixtures/sonarr/system_status.json");
    const SERIES: &str = include_str!("../../../../fixtures/sonarr/series.json");
    const EPISODE: &str = include_str!("../../../../fixtures/sonarr/episode.json");
    const ROOTFOLDER: &str = include_str!("../../../../fixtures/sonarr/rootfolder.json");
    const QUALITYPROFILE: &str = include_str!("../../../../fixtures/sonarr/qualityprofile.json");
    const TAG: &str = include_str!("../../../../fixtures/sonarr/tag.json");
    const INDEXER: &str = include_str!("../../../../fixtures/sonarr/indexer.json");
    const DOWNLOADCLIENT: &str = include_str!("../../../../fixtures/sonarr/downloadclient.json");

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn json_ok(body: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "application/json")
    }

    fn client(base_url: &str) -> SonarrClient {
        SonarrClient::new(OutboundClient::new().unwrap(), base_url, KEY)
    }

    async fn mount_get(server: &MockServer, url_path: &str, body: &str) {
        Mock::given(method("GET"))
            .and(path(url_path))
            .and(header("X-Api-Key", KEY))
            .and(header("User-Agent", AGENT))
            .and(header("Accept", "application/json"))
            .respond_with(json_ok(body))
            .expect(1)
            .mount(server)
            .await;
    }

    #[test]
    fn normalises_base_urls_with_or_without_url_base_and_api_prefix() {
        for (input, expected) in [
            (
                "http://sonarr:8989",
                "http://sonarr:8989/api/v3/system/status",
            ),
            (
                "http://sonarr:8989/",
                "http://sonarr:8989/api/v3/system/status",
            ),
            (
                "http://sonarr:8989/api/v3",
                "http://sonarr:8989/api/v3/system/status",
            ),
            (
                "http://sonarr:8989/sonarr",
                "http://sonarr:8989/sonarr/api/v3/system/status",
            ),
            (
                "http://sonarr:8989/sonarr/api/v3/",
                "http://sonarr:8989/sonarr/api/v3/system/status",
            ),
            (
                "  https://media.example/Sonarr/API/V3/?ignored=1#frag  ",
                "https://media.example/Sonarr/api/v3/system/status",
            ),
        ] {
            assert_eq!(
                endpoint_url(input, "system/status").as_deref(),
                Ok(expected),
                "{input}"
            );
        }
    }

    #[tokio::test]
    async fn system_status_parses_fixture() {
        let server = MockServer::start().await;
        mount_get(&server, "/api/v3/system/status", SYSTEM_STATUS).await;

        let status = client(&server.uri()).system_status().await.unwrap();
        assert_eq!(status.app_name, "Sonarr");
        assert_eq!(status.version, "5.0.0.3041");
    }

    #[tokio::test]
    async fn timeout_override_bounds_a_slow_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/system/status"))
            .respond_with(json_ok(SYSTEM_STATUS).set_delay(Duration::from_millis(300)))
            .mount(&server)
            .await;
        let client = client(&server.uri()).with_timeout(Duration::from_millis(40));
        let error = client.system_status().await.unwrap_err();
        assert!(matches!(error, SonarrError::Unavailable(_)), "{error:?}");
    }

    #[tokio::test]
    async fn series_and_episodes_parse_fixtures() {
        let server = MockServer::start().await;
        mount_get(&server, "/api/v3/series", SERIES).await;
        Mock::given(method("GET"))
            .and(path("/api/v3/episode"))
            .and(query_param("seriesId", "7"))
            .and(query_param("includeEpisodeFile", "true"))
            .and(header("X-Api-Key", KEY))
            .respond_with(json_ok(EPISODE))
            .expect(1)
            .mount(&server)
            .await;

        let client = client(&format!("{}/", server.uri()));
        let series = client.series().await.unwrap();
        assert_eq!(series.len(), 1);
        let expanse = &series[0];
        assert_eq!(expanse.id, 7);
        assert_eq!(expanse.tvdb_id, 280619);
        assert_eq!(expanse.tmdb_id, 63639);
        assert_eq!(expanse.status, SeriesStatusType::Ended);
        assert_eq!(expanse.root_folder_path, "/tv");
        assert_eq!(expanse.folder, "The Expanse");

        let episodes = client.episodes(7).await.unwrap();
        assert_eq!(episodes.len(), 1);
        let episode = &episodes[0];
        assert_eq!(episode.season_number, 1);
        assert_eq!(episode.episode_number, 1);
        assert!(episode.has_file);
        let file = episode.episode_file.as_ref().unwrap();
        assert_eq!(file.id, 201);
        assert_eq!(file.quality.quality.id, 20);
        assert_eq!(file.release_group, "GRP");
    }

    #[tokio::test]
    async fn series_stream_reads_the_fixture_one_series_at_a_time() {
        let server = MockServer::start().await;
        mount_get(&server, "/api/v3/series", SERIES).await;

        let mut stream = client(&server.uri()).series_stream().await.unwrap();
        let mut ids = Vec::new();
        while let Some(series) = stream.next().await.unwrap() {
            ids.push(series.id);
        }
        assert_eq!(ids, [7]);
    }

    #[tokio::test]
    async fn root_folders_quality_profiles_and_tags_parse_fixtures() {
        let server = MockServer::start().await;
        mount_get(&server, "/api/v3/rootfolder", ROOTFOLDER).await;
        mount_get(&server, "/api/v3/qualityprofile", QUALITYPROFILE).await;
        mount_get(&server, "/api/v3/tag", TAG).await;

        let client = client(&format!("{}/", server.uri()));

        let folders = client.root_folders().await.unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, "/tv");
        assert!(folders[0].accessible);

        let profiles = client.quality_profiles().await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "HD-1080p");
        assert_eq!(profiles[0].cutoff, 20);
        assert_eq!(profiles[0].format_items.len(), 1);
        assert_eq!(profiles[0].format_items[0].score, 50);

        let tags = client.tags().await.unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].label, "seerr");
    }

    #[tokio::test]
    async fn indexers_and_download_clients_parse_fixtures_and_fields() {
        let server = MockServer::start().await;
        mount_get(&server, "/api/v3/indexer", INDEXER).await;
        mount_get(&server, "/api/v3/downloadclient", DOWNLOADCLIENT).await;

        let client = client(&format!("{}/api/v3", server.uri()));

        let indexers = client.indexers().await.unwrap();
        assert_eq!(indexers.len(), 2);
        assert_eq!(indexers[0].implementation, "Torznab");
        assert_eq!(indexers[0].tags, [1]);
        assert_eq!(
            indexers[0]
                .field("baseUrl")
                .and_then(|field| field.value.as_ref())
                .and_then(serde_json::Value::as_str),
            Some("http://prowlarr:9696/1/")
        );
        let api_key = indexers[0].field("apiKey").unwrap();
        assert_eq!(api_key.privacy, PrivacyLevel::ApiKey);
        assert_eq!(
            api_key.value.as_ref().and_then(serde_json::Value::as_str),
            Some("********")
        );
        assert_eq!(indexers[1].implementation, "Newznab");

        let clients = client.download_clients().await.unwrap();
        assert_eq!(clients.len(), 2);
        assert_eq!(clients[0].implementation, "QBittorrent");
        assert!(clients[0].enable);
        assert_eq!(
            clients[0]
                .field("tvCategory")
                .and_then(|field| field.value.as_ref())
                .and_then(serde_json::Value::as_str),
            Some("sonarr")
        );
        assert_eq!(clients[1].implementation, "Sabnzbd");
        assert!(!clients[1].enable);
    }

    #[tokio::test]
    async fn status_codes_and_invalid_json_map_to_typed_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/system/status"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/tag"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/series"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/rootfolder"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal\n  error"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/collection"))
            .respond_with(json_ok("<html>login</html>"))
            .mount(&server)
            .await;

        let client = client(&server.uri());
        assert_eq!(
            client.system_status().await.unwrap_err(),
            SonarrError::Unauthorized
        );
        assert_eq!(client.tags().await.unwrap_err(), SonarrError::Unauthorized);
        assert_eq!(
            client.series().await.unwrap_err(),
            SonarrError::NotFound("series".to_owned())
        );
        assert_eq!(
            client.root_folders().await.unwrap_err(),
            SonarrError::Status {
                status: 500,
                detail: "Internal error".to_owned(),
            }
        );
    }

    #[tokio::test]
    async fn bad_urls_are_refused_before_any_request_is_sent() {
        assert_eq!(
            client("not a url").system_status().await.unwrap_err(),
            SonarrError::Url(UrlError::Invalid)
        );
        assert_eq!(
            client("ftp://sonarr:8989")
                .system_status()
                .await
                .unwrap_err(),
            SonarrError::Url(UrlError::Scheme)
        );
        assert_eq!(
            client("http://169.254.169.254:8989")
                .system_status()
                .await
                .unwrap_err(),
            SonarrError::Url(UrlError::Address)
        );
    }

    #[test]
    fn debug_hides_api_key_and_errors_format_clearly() {
        let client = client("http://sonarr:8989");
        let debug = format!("{client:?}");
        assert!(debug.contains("http://sonarr:8989"), "{debug}");
        assert!(!debug.contains(KEY), "{debug}");

        assert_eq!(
            SonarrError::Unauthorized.to_string(),
            "Sonarr refused the API key"
        );
        assert_eq!(
            SonarrError::NotFound("series".into()).to_string(),
            "Sonarr endpoint `series` was not found (HTTP 404)"
        );
        assert_eq!(
            SonarrError::InvalidResponse("bad json".into()).to_string(),
            "unexpected Sonarr answer: bad json"
        );
    }
}
