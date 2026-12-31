//! The SABnzbd API client (docs/08-integrations.md): the version call that
//! the test button uses, and the NZB calls (add, queue, history, delete).
//!
//! The queue and history calls follow the category of the download client.
//! A slot in another category is never listed and never touched, even when
//! its id is given. The client decides where it saves its releases; Unseenarr
//! reads `storage` from the history.

use std::collections::HashSet;
use std::fmt;

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::multipart::{Form, Part};
use reqwest::{Response, StatusCode};
use serde::Deserialize;

use crate::http::{OutboundClient, UrlError, check_forwarded_url};

#[derive(Debug, PartialEq, Eq)]
pub enum SabError {
    /// The URL failed the outbound check.
    Url(UrlError),
    /// SABnzbd answered and refused the API key (HTTP 401/403).
    ApiKey,
    /// SABnzbd refused the release itself. Another release can still use this
    /// client.
    Release(String),
    /// No answer, or an answer that is not the SABnzbd API.
    Unavailable(String),
}

impl fmt::Display for SabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(f, "{error}"),
            Self::ApiKey => f.write_str("SABnzbd refused the API key"),
            Self::Release(reason) => write!(f, "SABnzbd refused the release: {reason}"),
            Self::Unavailable(reason) => write!(f, "SABnzbd is not available: {reason}"),
        }
    }
}

impl std::error::Error for SabError {}

impl From<UrlError> for SabError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

/// A queue slot of the category, as `mode=queue` lists it.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct QueueItem {
    pub nzo_id: String,
    pub filename: String,
    pub cat: String,
    pub status: String,
    /// 0 to 100, as SABnzbd sends it (a string).
    pub percentage: String,
    /// Size in MB, as a string.
    pub mb: String,
    /// Remaining MB, as a string.
    pub mbleft: String,
}

/// A history slot of the category, as `mode=history` lists it.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct HistoryItem {
    pub nzo_id: String,
    pub name: String,
    pub category: String,
    pub status: String,
    /// Bytes.
    pub bytes: i64,
    /// The folder SABnzbd saved the release to, as SABnzbd sees it.
    pub storage: String,
    pub path: String,
    /// Why it failed; empty otherwise.
    pub fail_message: String,
}

pub struct SabClient {
    http: OutboundClient,
    base_url: String,
    api_key: String,
}

// Never shows the key.
impl fmt::Debug for SabClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SabClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// True for an HTTP status that explicitly refuses one release. Transient
/// answers (408, 429) and answers that do not clearly name the release stay
/// with the client so a retry cannot start a second download.
fn refuses_release(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::UNPROCESSABLE_ENTITY
    )
}

/// The step of the call, so an error says where it happened. The body is the
/// first words of a text answer.
async fn unexpected(step: &str, response: reqwest::Response, release: bool) -> SabError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let body: String = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect();
    let reason = if body.is_empty() {
        format!("{step} answered HTTP {status}")
    } else {
        format!("{step} answered HTTP {status}: {body}")
    };
    if release {
        SabError::Release(reason)
    } else {
        SabError::Unavailable(reason)
    }
}

fn unavailable(error: reqwest::Error) -> SabError {
    // `without_url`: the reason must not echo the address with credentials.
    SabError::Unavailable(error.without_url().to_string())
}

/// True when the error text names the API key.
fn is_api_key_error(text: &str) -> bool {
    text.to_ascii_lowercase().contains("api key")
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct QueueWrap {
    queue: QueueInner,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct QueueInner {
    slots: Vec<QueueItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct HistoryWrap {
    history: HistoryInner,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct HistoryInner {
    noofslots: usize,
    slots: Vec<HistoryItem>,
}

#[derive(Debug, Deserialize)]
struct VersionAnswer {
    version: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AddAnswer {
    nzo_ids: Vec<String>,
}

impl SabClient {
    /// `base_url` is the SABnzbd address, for example `http://sabnzbd:8080`.
    pub fn new(http: OutboundClient, base_url: &str, api_key: &str) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
        }
    }

    /// One GET to `{base_url}/api` with `output=json`, `apikey={key}` and
    /// the call's params. Returns the JSON answer, or the call's error.
    async fn api(
        &self,
        step: &str,
        params: &[(&str, &str)],
    ) -> Result<serde_json::Value, SabError> {
        self.api_with(step, params, false).await
    }

    /// `api`, with `release_refusals` set for calls that add one release:
    /// a refusal status or `status: false` is about the release, not the
    /// client.
    async fn api_with(
        &self,
        step: &str,
        params: &[(&str, &str)],
        release_refusals: bool,
    ) -> Result<serde_json::Value, SabError> {
        let url = format!("{}/api", self.base_url);
        let mut request = self.http.get(&url)?;
        request = request.query(&[("output", "json"), ("apikey", self.api_key.as_str())]);
        for (key, value) in params {
            request = request.query(&[(key, value)]);
        }
        let response = request.send().await.map_err(unavailable)?;
        self.handle_api_response(step, response, release_refusals)
            .await
    }

    async fn handle_api_response(
        &self,
        step: &str,
        response: Response,
        release_refusals: bool,
    ) -> Result<serde_json::Value, SabError> {
        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(SabError::ApiKey),
            status if !status.is_success() => {
                let release = release_refusals && refuses_release(status);
                return Err(unexpected(step, response, release).await);
            }
            _ => {}
        }
        let text = response.text().await.map_err(unavailable)?;
        let json: serde_json::Value = serde_json::from_str(&text)
            .map_err(|_| SabError::Unavailable(format!("{step} did not answer with JSON")))?;
        if json.get("status").and_then(|s| s.as_bool()) == Some(false) {
            let error = json
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or_default();
            if is_api_key_error(error) {
                return Err(SabError::ApiKey);
            }
            let reason = if error.is_empty() {
                format!("{step} reported a failure")
            } else {
                format!("{step}: {error}")
            };
            if release_refusals {
                return Err(SabError::Release(reason));
            }
            return Err(SabError::Unavailable(reason));
        }
        Ok(json)
    }

    /// Authenticates with the key and returns the version, e.g. "4.3.2".
    /// An empty category is refused first: it can never hold our slots.
    pub async fn test(&self, category: &str) -> Result<String, SabError> {
        check_category(category)?;
        // The version call does not require the key, so the queue call runs
        // first: it rejects a wrong key.
        self.api(
            "the queue call",
            &[("mode", "queue"), ("cat", category), ("limit", "1")],
        )
        .await?;
        let json = self.api("the version call", &[("mode", "version")]).await?;
        let answer: VersionAnswer = serde_json::from_value(json).map_err(|_| {
            SabError::Unavailable("the version call did not return a version".to_owned())
        })?;
        if answer.version.trim().is_empty() {
            return Err(SabError::Unavailable(
                "the version call did not return a version".to_owned(),
            ));
        }
        Ok(answer.version)
    }

    /// Adds the http(s) URL of an NZB under `category`, with an optional
    /// display name, and returns the first nzo id SABnzbd assigned.
    pub async fn add(
        &self,
        category: &str,
        url: &str,
        name: Option<&str>,
    ) -> Result<Option<String>, SabError> {
        check_category(category)?;
        // SABnzbd fetches this URL itself, so it passes the forwarded URL
        // check (docs/11): http(s) only, and no blocked address class,
        // literal or resolved.
        check_forwarded_url(url)
            .await
            .map_err(|error| SabError::Release(error.to_string()))?;
        let nzbname = name.filter(|n| !n.trim().is_empty());
        let mut params = vec![("mode", "addurl"), ("name", url), ("cat", category)];
        if let Some(nzbname) = nzbname {
            params.push(("nzbname", nzbname));
        }
        let json = self.api_with("the add call", &params, true).await?;
        let answer: AddAnswer = serde_json::from_value(json).map_err(|_| {
            SabError::Unavailable("the add call did not answer with JSON".to_owned())
        })?;
        Ok(answer.nzo_ids.into_iter().next())
    }

    /// Uploads an NZB file under `category` with `mode=addfile`, with an
    /// optional display name, and returns the first nzo id SABnzbd assigned.
    pub async fn add_file(
        &self,
        category: &str,
        filename: &str,
        nzb: &[u8],
        name: Option<&str>,
    ) -> Result<Option<String>, SabError> {
        check_category(category)?;
        let url = format!("{}/api", self.base_url);
        let mut request = self.http.post(&url)?.query(&[
            ("output", "json"),
            ("apikey", self.api_key.as_str()),
            ("mode", "addfile"),
            ("cat", category),
        ]);
        if let Some(nzbname) = name.filter(|name| !name.trim().is_empty()) {
            request = request.query(&[("nzbname", nzbname)]);
        }
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/x-nzb"));
        let part = Part::bytes(nzb.to_vec())
            .file_name(filename.to_owned())
            .headers(headers);
        let response = request
            .multipart(Form::new().part("name", part))
            .send()
            .await
            .map_err(unavailable)?;
        let json = self
            .handle_api_response("the add call", response, true)
            .await?;
        let answer: AddAnswer = serde_json::from_value(json).map_err(|_| {
            SabError::Unavailable("the add call did not answer with JSON".to_owned())
        })?;
        Ok(answer.nzo_ids.into_iter().next())
    }

    /// The queue slots of `category`, and no others.
    pub async fn queue(&self, category: &str) -> Result<Vec<QueueItem>, SabError> {
        check_category(category)?;
        let json = self
            .api("the queue call", &[("mode", "queue"), ("cat", category)])
            .await?;
        let wrap: QueueWrap = serde_json::from_value(json).map_err(|_| {
            SabError::Unavailable("the queue call did not answer with JSON".to_owned())
        })?;
        Ok(wrap
            .queue
            .slots
            .into_iter()
            .filter(|slot| slot.cat == category)
            .collect())
    }

    /// The history slots of `category`, and no others.
    pub async fn history(&self, category: &str) -> Result<Vec<HistoryItem>, SabError> {
        check_category(category)?;
        let mut start = 0_usize;
        let mut slots = Vec::new();
        loop {
            let start_param = start.to_string();
            let json = self
                .api(
                    "the history call",
                    &[
                        ("mode", "history"),
                        ("cat", category),
                        ("limit", "100"),
                        ("start", &start_param),
                    ],
                )
                .await?;
            let wrap: HistoryWrap = serde_json::from_value(json).map_err(|_| {
                SabError::Unavailable("the history call did not answer with JSON".to_owned())
            })?;
            let page_len = wrap.history.slots.len();
            slots.extend(
                wrap.history
                    .slots
                    .into_iter()
                    .filter(|slot| slot.category == category),
            );

            // Advance by data actually returned. A zero-length page or a
            // reached total ends pagination; saturating arithmetic and the
            // max-offset guard prevent malformed totals from looping forever.
            if page_len == 0 || start.saturating_add(page_len) >= wrap.history.noofslots {
                break;
            }
            start = start.saturating_add(page_len);
            if start == usize::MAX {
                break;
            }
        }
        Ok(slots)
    }

    /// Deletes the given ids that are in `category`, from the queue or the
    /// history, and returns the ids actually deleted (queue first).
    pub async fn delete(
        &self,
        category: &str,
        ids: &[String],
        delete_files: bool,
    ) -> Result<Vec<String>, SabError> {
        check_category(category)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let queue_ids: Vec<String> = self
            .queue(category)
            .await?
            .into_iter()
            .map(|slot| slot.nzo_id)
            .filter(|id| wanted.contains(id.as_str()))
            .collect();
        let history_ids: Vec<String> = self
            .history(category)
            .await?
            .into_iter()
            .map(|slot| slot.nzo_id)
            .filter(|id| wanted.contains(id.as_str()))
            .collect();
        let flag = if delete_files { "1" } else { "0" };
        for id in &queue_ids {
            self.api(
                "the delete call",
                &[
                    ("mode", "queue"),
                    ("name", "delete"),
                    ("value", id.as_str()),
                    ("del_files", flag),
                ],
            )
            .await?;
        }
        for id in &history_ids {
            self.api(
                "the delete call",
                &[
                    ("mode", "history"),
                    ("name", "delete"),
                    ("value", id.as_str()),
                    ("archive", "0"),
                    ("del_files", flag),
                ],
            )
            .await?;
        }
        Ok(queue_ids.into_iter().chain(history_ids).collect())
    }
}

/// An empty category matches the slots that have none, which are not ours.
fn check_category(category: &str) -> Result<(), SabError> {
    if category.trim().is_empty() {
        return Err(SabError::Unavailable("the category is empty".to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_string_contains, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::http::UrlError;

    const QUEUE: &str = include_str!("../../../fixtures/sabnzbd/queue.json");
    const HISTORY: &str = include_str!("../../../fixtures/sabnzbd/history.json");
    const VERSION: &str = include_str!("../../../fixtures/sabnzbd/version.json");
    const ADDURL: &str = include_str!("../../../fixtures/sabnzbd/addurl.json");

    fn client(server: &MockServer) -> SabClient {
        SabClient::new(
            OutboundClient::new().unwrap(),
            &format!("{}/", server.uri()),
            "secret",
        )
    }

    #[tokio::test]
    async fn test_validates_the_key_and_reports_the_version() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "queue"))
            .and(query_param("apikey", "secret"))
            .respond_with(ResponseTemplate::new(200).set_body_string(QUEUE))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "version"))
            .and(query_param("apikey", "secret"))
            .respond_with(ResponseTemplate::new(200).set_body_string(VERSION))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(client(&server).test("radarr").await.as_deref(), Ok("4.3.2"));
    }

    #[tokio::test]
    async fn a_refused_key_is_named_and_html_is_unavailable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(401).set_body_string("error: API Key Incorrect"))
            .mount(&server)
            .await;
        assert_eq!(client(&server).test("radarr").await, Err(SabError::ApiKey));

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
            .mount(&server)
            .await;
        assert!(matches!(
            client(&server).test("radarr").await,
            Err(SabError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn add_sends_the_url_category_and_name() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "addurl"))
            .and(query_param(
                "name",
                "https://indexer.example/dl/1.nzb?key=k",
            ))
            .and(query_param("cat", "radarr"))
            .and(query_param("nzbname", "Movie.2024"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ADDURL))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            client(&server)
                .add(
                    "radarr",
                    "https://indexer.example/dl/1.nzb?key=k",
                    Some("Movie.2024")
                )
                .await,
            Ok(Some("SABnzbd_nzo_kyt1f0".to_owned()))
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "addurl"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"status": false, "nzo_ids": []}"#),
            )
            .mount(&server)
            .await;
        assert!(matches!(
            client(&server)
                .add("radarr", "https://indexer.example/dl/1.nzb", None)
                .await,
            Err(SabError::Release(_))
        ));
    }

    #[tokio::test]
    async fn add_file_posts_the_nzb_as_multipart_with_mode_addfile() {
        let server = MockServer::start().await;
        let nzb = b"<?xml version=\"1.0\"?><nzb><file/></nzb>";
        Mock::given(method("POST"))
            .and(path("/api"))
            .and(query_param("mode", "addfile"))
            .and(query_param("apikey", "secret"))
            .and(query_param("cat", "radarr"))
            .and(query_param("nzbname", "Movie.2024"))
            .and(body_string_contains("name=\"name\""))
            .and(body_string_contains("filename=\"Movie.2024.nzb\""))
            .and(body_string_contains(
                "<?xml version=\"1.0\"?><nzb><file/></nzb>",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string(ADDURL))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            client(&server)
                .add_file("radarr", "Movie.2024.nzb", nzb, Some("Movie.2024"))
                .await,
            Ok(Some("SABnzbd_nzo_kyt1f0".to_owned()))
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0]
                .headers
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .map(|value| value.starts_with("multipart/form-data; boundary=")),
            Some(true)
        );

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api"))
            .and(query_param("mode", "addfile"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"status": false, "nzo_ids": []}"#),
            )
            .mount(&server)
            .await;
        assert!(matches!(
            client(&server).add_file("radarr", "1.nzb", nzb, None).await,
            Err(SabError::Release(_))
        ));
        assert!(matches!(
            client(&server).add_file(" ", "1.nzb", nzb, None).await,
            Err(SabError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn an_add_refusal_is_a_release_error_and_other_answers_are_unavailable() {
        for (status, release) in [
            (400, true),
            (413, true),
            (415, true),
            (422, true),
            (404, false),
            (408, false),
            (429, false),
            (500, false),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("mode", "addurl"))
                .respond_with(ResponseTemplate::new(status).set_body_string("no"))
                .mount(&server)
                .await;
            let error = client(&server)
                .add("radarr", "https://indexer.example/dl/1.nzb", None)
                .await
                .unwrap_err();
            if release {
                assert!(matches!(error, SabError::Release(_)), "{status}: {error}");
            } else {
                assert!(
                    matches!(error, SabError::Unavailable(_)),
                    "{status}: {error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn add_rejects_an_empty_category_and_a_non_http_url() {
        let server = MockServer::start().await;
        let client = client(&server);
        assert!(
            client
                .add("", "https://example.org/1.nzb", None)
                .await
                .is_err()
        );
        assert!(
            client
                .add(" ", "https://example.org/1.nzb", None)
                .await
                .is_err()
        );
        assert!(matches!(
            client.add("radarr", "magnet:?xt=urn:btih:abc", None).await,
            Err(SabError::Release(_))
        ));
        assert!(matches!(
            client.add("radarr", "file:///etc/passwd", None).await,
            Err(SabError::Release(_))
        ));
        assert!(matches!(
            client.add("radarr", "not a url", None).await,
            Err(SabError::Release(_))
        ));
        // One URL of every blocked address class: SABnzbd would fetch the
        // NZB itself, so none of these may reach it (docs/11).
        for url in [
            "http://169.254.169.254/file.nzb",
            "http://[fe80::1]/file.nzb",
            "http://0.0.0.0/file.nzb",
            "http://[::]/file.nzb",
            "http://255.255.255.255/file.nzb",
            "http://224.0.0.1/file.nzb",
            "http://[ff02::1]/file.nzb",
            "http://[::ffff:169.254.169.254]/file.nzb",
            "http://2852039166/file.nzb",
        ] {
            assert_eq!(
                client.add("radarr", url, None).await,
                Err(SabError::Release(UrlError::Address.to_string())),
                "{url}"
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn add_forwards_a_local_name_that_resolves_to_an_allowed_address() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "addurl"))
            .and(query_param("name", "http://localhost/file.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ADDURL))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            client(&server)
                .add("radarr", "http://localhost/file.nzb", None)
                .await,
            Ok(Some("SABnzbd_nzo_kyt1f0".to_owned()))
        );
    }

    #[tokio::test]
    async fn test_refuses_an_empty_category_before_any_call() {
        let server = MockServer::start().await;
        let client = client(&server);
        for category in ["", " "] {
            assert_eq!(
                client.test(category).await,
                Err(SabError::Unavailable("the category is empty".to_owned())),
                "{category:?}"
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn queue_holds_only_the_category_and_sends_it() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "queue"))
            .and(query_param("cat", "radarr"))
            .respond_with(ResponseTemplate::new(200).set_body_string(QUEUE))
            .expect(1)
            .mount(&server)
            .await;
        let slots = client(&server).queue("radarr").await.unwrap();
        let ids: Vec<_> = slots.iter().map(|s| s.nzo_id.as_str()).collect();
        assert_eq!(ids, ["SABnzbd_nzo_kyt1f0", "SABnzbd_nzo_kyt1f1"]);
        assert_eq!(slots[0].percentage, "42");
        assert_eq!(slots[0].mb, "1024.00");
    }

    #[tokio::test]
    async fn history_holds_only_the_category_and_sends_it() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .respond_with(ResponseTemplate::new(200).set_body_string(HISTORY))
            .expect(1)
            .mount(&server)
            .await;
        let slots = client(&server).history("radarr").await.unwrap();
        let ids: Vec<_> = slots.iter().map(|s| s.nzo_id.as_str()).collect();
        assert_eq!(ids, ["SABnzbd_nzo_h1", "SABnzbd_nzo_h3"]);
        assert_eq!(slots[0].bytes, 4_294_967_296);
    }

    fn history_page(start: usize, count: usize, noofslots: usize) -> String {
        let slots: Vec<_> = (start..start + count)
            .map(|index| {
                serde_json::json!({
                    "nzo_id": format!("history-{index}"),
                    "name": format!("release-{index}"),
                    "category": "radarr",
                    "status": "Completed",
                    "bytes": 42,
                    "storage": "/downloads",
                    "path": "/downloads",
                    "fail_message": ""
                })
            })
            .collect();
        serde_json::json!({ "history": { "noofslots": noofslots, "slots": slots } }).to_string()
    }

    #[tokio::test]
    async fn history_reads_every_page() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .and(query_param("limit", "100"))
            .and(query_param("start", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_string(history_page(0, 100, 150)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .and(query_param("limit", "100"))
            .and(query_param("start", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_string(history_page(100, 50, 150)))
            .expect(1)
            .mount(&server)
            .await;

        let slots = client(&server).history("radarr").await.unwrap();
        assert_eq!(slots.len(), 150);
        assert_eq!(slots.first().unwrap().nzo_id, "history-0");
        assert_eq!(slots.last().unwrap().nzo_id, "history-149");
    }

    #[tokio::test]
    async fn history_continues_after_a_short_page_when_more_slots_are_reported() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .and(query_param("limit", "100"))
            .and(query_param("start", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_string(history_page(0, 2, 5)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .and(query_param("limit", "100"))
            .and(query_param("start", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_string(history_page(2, 3, 5)))
            .expect(1)
            .mount(&server)
            .await;

        let slots = client(&server).history("radarr").await.unwrap();
        assert_eq!(slots.len(), 5);
        assert_eq!(slots.last().unwrap().nzo_id, "history-4");
    }

    #[tokio::test]
    async fn test_rejects_missing_empty_and_whitespace_versions() {
        for body in [
            r#"{"status":true}"#,
            r#"{"status":true,"version":""}"#,
            r#"{"status":true,"version":" \t\n "}"#,
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("mode", "queue"))
                .respond_with(ResponseTemplate::new(200).set_body_string(QUEUE))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("mode", "version"))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;

            assert_eq!(
                client(&server).test("radarr").await,
                Err(SabError::Unavailable(
                    "the version call did not return a version".to_owned()
                ))
            );
        }
    }

    #[tokio::test]
    async fn delete_touches_only_our_ids_and_reports_them() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "queue"))
            .and(query_param("cat", "radarr"))
            .respond_with(ResponseTemplate::new(200).set_body_string(QUEUE))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .respond_with(ResponseTemplate::new(200).set_body_string(HISTORY))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "queue"))
            .and(query_param("name", "delete"))
            .and(query_param("value", "SABnzbd_nzo_kyt1f0"))
            .and(query_param("del_files", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"status": true}"#))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("name", "delete"))
            .and(query_param("value", "SABnzbd_nzo_h3"))
            .and(query_param("archive", "0"))
            .and(query_param("del_files", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"status": true}"#))
            .expect(1)
            .mount(&server)
            .await;
        // The tv ids must provoke no delete request.
        for id in ["SABnzbd_nzo_kyt1f2", "SABnzbd_nzo_h2"] {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("value", id))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"status": true}"#))
                .expect(0)
                .mount(&server)
                .await;
        }
        let asked = [
            "SABnzbd_nzo_kyt1f0",
            "SABnzbd_nzo_h3",
            "SABnzbd_nzo_kyt1f2",
            "SABnzbd_nzo_h2",
        ]
        .map(String::from);
        assert_eq!(
            client(&server).delete("radarr", &asked, true).await,
            Ok(vec![
                "SABnzbd_nzo_kyt1f0".to_owned(),
                "SABnzbd_nzo_h3".to_owned()
            ])
        );
    }

    #[tokio::test]
    async fn delete_finds_history_ids_on_later_pages() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "queue"))
            .and(query_param("cat", "radarr"))
            .respond_with(ResponseTemplate::new(200).set_body_string(QUEUE))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .and(query_param("start", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_string(history_page(0, 100, 150)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("cat", "radarr"))
            .and(query_param("start", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_string(history_page(100, 50, 150)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "history"))
            .and(query_param("name", "delete"))
            .and(query_param("value", "history-149"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"status": true}"#))
            .expect(1)
            .mount(&server)
            .await;

        let ids = vec!["history-149".to_owned()];
        assert_eq!(
            client(&server).delete("radarr", &ids, false).await,
            Ok(vec!["history-149".to_owned()])
        );
    }

    #[tokio::test]
    async fn an_empty_id_list_makes_no_call() {
        let server = MockServer::start().await;
        let uri = server.uri();
        drop(server);
        let client = SabClient::new(OutboundClient::new().unwrap(), &uri, "secret");
        assert_eq!(client.delete("radarr", &[], true).await, Ok(vec![]));
    }

    #[test]
    fn debug_hides_the_key() {
        let client = SabClient::new(
            OutboundClient::new().unwrap(),
            "http://sab",
            "supersecretkey",
        );
        let shown = format!("{client:?}");
        assert!(!shown.contains("supersecretkey"), "{shown}");
        assert!(shown.contains("http://sab"));
    }

    #[tokio::test]
    async fn a_refused_address_is_not_called() {
        let client = SabClient::new(
            OutboundClient::new().unwrap(),
            "http://169.254.169.254",
            "secret",
        );
        assert_eq!(
            client.test("radarr").await,
            Err(SabError::Url(UrlError::Address))
        );
    }
}
