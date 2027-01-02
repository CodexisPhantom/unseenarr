//! Indexer sync clients for Mylar3 and LazyLibrarian (ADR 0016, issue #734).
//! Both apps serve provider commands from `GET /api` with query parameters
//! and answer with a JSON envelope. Only the provider commands are called.

use std::fmt;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use unseenarr_core::http::{OutboundClient, UrlError};

use crate::sync::{AppKind, SyncError, base};

const AGENT: &str = concat!("Unseenarr/", env!("CARGO_PKG_VERSION"));

/// The newznab or torznab provider type of a book app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderType {
    Torznab,
    Newznab,
}

impl ProviderType {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "torznab" => Some(Self::Torznab),
            "newznab" => Some(Self::Newznab),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Torznab => "torznab",
            Self::Newznab => "newznab",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Torznab => "Torznab",
            Self::Newznab => "Newznab",
        }
    }

    pub const fn protocol(self) -> &'static str {
        match self {
            Self::Torznab => "torrent",
            Self::Newznab => "usenet",
        }
    }
}

/// One provider of Mylar3 or LazyLibrarian, reduced to the fields both apps
/// list and Unseenarr manages.
#[derive(Clone, PartialEq, Eq)]
pub struct BookIndexer {
    pub provider_type: ProviderType,
    pub name: String,
    pub host: String,
    pub api_key: String,
    pub categories: Vec<i32>,
    pub enabled: bool,
    /// Mylar3's numeric provider id, used by `changeProvider` and
    /// `delProvider`.
    pub remote_id: Option<i32>,
    /// Mylar3's newznab uid, kept when `changeProvider` rewrites categories.
    pub uid: Option<String>,
}

impl fmt::Debug for BookIndexer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BookIndexer")
            .field("provider_type", &self.provider_type)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("api_key", &"[redacted]")
            .field("categories", &self.categories)
            .field("enabled", &self.enabled)
            .field("remote_id", &self.remote_id)
            .field("uid", &self.uid)
            .finish()
    }
}

impl BookIndexer {
    pub fn new(
        provider_type: ProviderType,
        name: &str,
        host: &str,
        api_key: &str,
        categories: &[i32],
        enabled: bool,
    ) -> Self {
        let mut categories = categories.to_vec();
        categories.sort_unstable();
        categories.dedup();
        Self {
            provider_type,
            name: name.to_owned(),
            host: host.to_owned(),
            api_key: api_key.to_owned(),
            categories,
            enabled,
            remote_id: None,
            uid: None,
        }
    }

    /// The stable identifier of a provider in an app that keys providers by
    /// display name and type.
    pub fn remote_key(&self) -> String {
        remote_key(self.provider_type, &self.name)
    }

    /// True when the provider already has the managed values in `self`.
    pub fn same_managed(&self, current: &Self) -> bool {
        self.provider_type == current.provider_type
            && self.name == current.name
            && self.host.trim_end_matches('/') == current.host.trim_end_matches('/')
            && (self.api_key == current.api_key || current.api_key == "********")
            && self.categories == current.categories
            && self.enabled == current.enabled
    }
}

/// The provider identity both book apps use in place of a numeric id.
pub fn remote_key(provider_type: ProviderType, name: &str) -> String {
    format!("{}:{name}", provider_type.as_str())
}

/// Parses the comma and hash separated category list Mylar3 and LazyLibrarian
/// store.
pub fn parse_categories(raw: &str) -> Vec<i32> {
    let mut categories: Vec<i32> = raw
        .split(|c: char| c == ',' || c == '#' || c.is_whitespace())
        .filter_map(|part| part.trim().parse::<i32>().ok())
        .filter(|id| *id >= 0)
        .collect();
    categories.sort_unstable();
    categories.dedup();
    categories
}

fn category_string(categories: &[i32]) -> String {
    categories
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn snippet(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

fn scrub(text: &str, keys: &[&str]) -> String {
    let mut text = text.to_owned();
    for key in keys {
        if !key.is_empty() {
            text = text.replace(key, "[redacted]");
        }
    }
    text
}

/// Builds `<base>/api?cmd=<cmd>&apikey=<key>&...` after the outbound URL
/// check, dropping an `api`, `api/v1` or `api/v3` suffix from the user URL.
fn command_url(
    base_url: &str,
    cmd: &str,
    api_key: &str,
    params: &[(&str, &str)],
) -> Result<String, UrlError> {
    let mut url = base(base_url)?;
    let path = url.path().trim_end_matches('/').to_owned();
    let path = if path.is_empty() {
        "/api".to_owned()
    } else {
        format!("{path}/api")
    };
    url.set_path(&path);
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("cmd", cmd);
        pairs.append_pair("apikey", api_key);
        for (name, value) in params {
            pairs.append_pair(name, value);
        }
    }
    Ok(url.into())
}

#[derive(Debug, Deserialize, Default)]
struct ApiError {
    #[serde(default, alias = "Code")]
    code: i32,
    #[serde(default, alias = "Message")]
    message: String,
}

#[derive(Debug, Deserialize, Default)]
struct StatusEnvelope {
    #[serde(default, alias = "Success")]
    success: bool,
    #[serde(default, alias = "Error")]
    error: Option<ApiError>,
}

#[derive(Debug, Deserialize, Default)]
struct ListEnvelope {
    #[serde(default, alias = "Success")]
    success: bool,
    #[serde(default, alias = "Error")]
    error: Option<ApiError>,
    #[serde(default, alias = "Data")]
    data: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
struct ListData {
    #[serde(default, alias = "Newznabs")]
    newznabs: Vec<ListItem>,
    #[serde(default, alias = "Torznabs")]
    torznabs: Vec<ListItem>,
}

#[derive(Debug, Deserialize, Default)]
struct ListItem {
    #[serde(default, alias = "Id")]
    id: Option<i32>,
    #[serde(default, alias = "Name")]
    name: String,
    #[serde(default, alias = "Host")]
    host: String,
    #[serde(default, alias = "Apikey")]
    apikey: String,
    #[serde(default, alias = "Uid")]
    uid: Option<String>,
    #[serde(default, alias = "Categories")]
    categories: Option<String>,
    #[serde(default, alias = "Enabled", deserialize_with = "boolish")]
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Boolish {
    Bool(bool),
    Int(i64),
    Str(String),
    Null,
}

fn boolish<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Boolish::deserialize(deserializer)? {
        Boolish::Bool(value) => value,
        Boolish::Int(value) => value != 0,
        Boolish::Str(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        ),
        Boolish::Null => false,
    })
}

/// Writes only the provider commands of one book app.
#[derive(Clone)]
pub struct BookIndexerClient {
    http: OutboundClient,
    base_url: String,
    api_key: String,
    kind: AppKind,
    timeout: Option<Duration>,
}

impl fmt::Debug for BookIndexerClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BookIndexerClient")
            .field("base_url", &self.base_url)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl BookIndexerClient {
    pub fn new(http: OutboundClient, base_url: &str, api_key: &str, kind: AppKind) -> Self {
        Self {
            http,
            base_url: base_url.trim().to_owned(),
            api_key: api_key.to_owned(),
            kind,
            timeout: None,
        }
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    fn list_command(&self) -> Result<&'static str, SyncError> {
        match self.kind {
            AppKind::Mylar3 => Ok("listProviders"),
            AppKind::LazyLibrarian => Ok("listNabProviders"),
            _ => Err(SyncError::InvalidResponse("not a book app kind".to_owned())),
        }
    }

    async fn send(
        &self,
        cmd: &str,
        params: &[(&str, &str)],
        extra_key: Option<&str>,
    ) -> Result<String, SyncError> {
        let url = command_url(&self.base_url, cmd, &self.api_key, params)?;
        let mut request = self
            .http
            .request(reqwest::Method::GET, &url)?
            .header(USER_AGENT, AGENT)
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/json");
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout);
        }
        let response = request
            .send()
            .await
            .map_err(|error| SyncError::Unavailable(error.without_url().to_string()))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if status.is_success() {
            if text.trim().is_empty() {
                return Err(SyncError::InvalidResponse(format!("{cmd}: empty answer")));
            }
            return Ok(text);
        }
        let mut keys = vec![self.api_key.as_str()];
        if let Some(key) = extra_key {
            keys.push(key);
        }
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SyncError::Unauthorized),
            StatusCode::NOT_FOUND => Err(SyncError::NotFound(cmd.to_owned())),
            _ => Err(SyncError::Status {
                status: status.as_u16(),
                detail: snippet(&scrub(&text, &keys)),
            }),
        }
    }

    fn envelope_error(
        &self,
        cmd: &str,
        error: Option<ApiError>,
        raw: &str,
        extra_key: Option<&str>,
    ) -> SyncError {
        let mut keys = vec![self.api_key.as_str()];
        if let Some(key) = extra_key {
            keys.push(key);
        }
        let Some(error) = error else {
            return SyncError::Api {
                code: 0,
                message: snippet(&scrub(raw, &keys)),
            };
        };
        let message = scrub(&error.message, &keys);
        let lower = message.to_ascii_lowercase();
        if matches!(error.code, 401 | 403)
            || lower.contains("incorrect api key")
            || lower.contains("missing api key")
        {
            return SyncError::Unauthorized;
        }
        if error.code == 409 || lower.contains("already exists") || lower.contains("already exist")
        {
            return SyncError::NameTaken;
        }
        if lower.contains("nothing to change") {
            return SyncError::Api {
                code: error.code,
                message: snippet(&message),
            };
        }
        if matches!(error.code, 404)
            || lower.contains("not found")
            || lower.contains("does not exist")
        {
            return SyncError::NotFound(cmd.to_owned());
        }
        SyncError::Api {
            code: error.code,
            message: snippet(&message),
        }
    }

    async fn run_status(
        &self,
        cmd: &str,
        params: &[(&str, &str)],
        extra_key: Option<&str>,
    ) -> Result<(), SyncError> {
        let body = self.send(cmd, params, extra_key).await?;
        let envelope: StatusEnvelope = serde_json::from_str(&body)
            .map_err(|error| SyncError::InvalidResponse(format!("{cmd}: {error}")))?;
        if envelope.success {
            return Ok(());
        }
        Err(self.envelope_error(cmd, envelope.error, &body, extra_key))
    }

    /// `GET /api?cmd=listProviders` on Mylar3 or `cmd=listNabProviders` on
    /// LazyLibrarian.
    pub async fn indexers(&self) -> Result<Vec<BookIndexer>, SyncError> {
        let cmd = self.list_command()?;
        let body = self.send(cmd, &[], None).await?;
        let envelope: ListEnvelope = serde_json::from_str(&body)
            .map_err(|error| SyncError::InvalidResponse(format!("{cmd}: {error}")))?;
        if !envelope.success {
            return Err(self.envelope_error(cmd, envelope.error, &body, None));
        }
        let data: ListData = serde_json::from_value(envelope.data.unwrap_or(Value::Null))
            .map_err(|error| SyncError::InvalidResponse(format!("{cmd}: {error}")))?;
        let mut indexers = Vec::with_capacity(data.newznabs.len() + data.torznabs.len());
        for (provider_type, items) in [
            (ProviderType::Newznab, data.newznabs),
            (ProviderType::Torznab, data.torznabs),
        ] {
            for item in items {
                let name = if item.name.trim().is_empty() {
                    continue;
                } else {
                    item.name
                };
                let categories = item
                    .categories
                    .as_deref()
                    .map(parse_categories)
                    .unwrap_or_default();
                let mut indexer = BookIndexer::new(
                    provider_type,
                    &name,
                    &item.host,
                    &item.apikey,
                    &categories,
                    item.enabled,
                );
                indexer.remote_id = item.id;
                indexer.uid = item.uid;
                indexers.push(indexer);
            }
        }
        Ok(indexers)
    }

    /// `GET /api?cmd=addProvider`
    pub async fn add_indexer(&self, indexer: &BookIndexer) -> Result<(), SyncError> {
        let categories = category_string(&indexer.categories);
        let enabled = if indexer.enabled { "true" } else { "false" };
        let params = [
            ("name", indexer.name.as_str()),
            ("providertype", indexer.provider_type.as_str()),
            ("host", indexer.host.as_str()),
            ("prov_apikey", indexer.api_key.as_str()),
            ("enabled", enabled),
            ("categories", categories.as_str()),
        ];
        self.run_status("addProvider", &params, Some(&indexer.api_key))
            .await
    }

    /// `GET /api?cmd=changeProvider`. Mylar3 matches by `prov_id` and keeps a
    /// newznab provider's `uid`; LazyLibrarian matches by the provider name.
    pub async fn update_indexer(
        &self,
        current: &BookIndexer,
        indexer: &BookIndexer,
    ) -> Result<(), SyncError> {
        let categories = category_string(&indexer.categories);
        let enabled = if indexer.enabled { "true" } else { "false" };
        let remote_id = current.remote_id.map(|id| id.to_string());
        let mut params = vec![
            ("altername", indexer.name.as_str()),
            ("providertype", indexer.provider_type.as_str()),
            ("host", indexer.host.as_str()),
            ("prov_apikey", indexer.api_key.as_str()),
            ("enabled", enabled),
            ("categories", categories.as_str()),
        ];
        if self.kind == AppKind::Mylar3 {
            if let Some(id) = remote_id.as_deref() {
                params.push(("prov_id", id));
            } else {
                params.push(("name", current.name.as_str()));
            }
            if current.provider_type == ProviderType::Newznab
                && let Some(uid) = current.uid.as_deref()
            {
                params.push(("uid", uid));
            }
        } else {
            params.push(("name", current.name.as_str()));
        }
        self.run_status("changeProvider", &params, Some(&indexer.api_key))
            .await
    }

    /// `GET /api?cmd=delProvider`. Mylar3 matches by `prov_id` when it has
    /// one; LazyLibrarian matches by the provider name.
    pub async fn delete_indexer(&self, current: &BookIndexer) -> Result<(), SyncError> {
        let remote_id = current.remote_id.map(|id| id.to_string());
        let mut params = vec![
            ("name", current.name.as_str()),
            ("providertype", current.provider_type.as_str()),
        ];
        if self.kind == AppKind::Mylar3
            && let Some(id) = remote_id.as_deref()
        {
            params.push(("prov_id", id));
        }
        self.run_status("delProvider", &params, None).await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const MYLAR3: &str = include_str!("../../../fixtures/indexer_sync/mylar3.json");
    const LAZYLIBRARIAN: &str = include_str!("../../../fixtures/indexer_sync/lazylibrarian.json");
    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const FEED_KEY: &str = "feed-secret-key-abcdefghijklmnop";

    fn book_client(server: &MockServer, kind: AppKind) -> BookIndexerClient {
        BookIndexerClient::new(OutboundClient::new().unwrap(), &server.uri(), KEY, kind)
    }

    fn json_body(body: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(body)
    }

    #[test]
    fn provider_types_and_categories_parse_both_app_shapes() {
        assert_eq!(ProviderType::parse("Newznab"), Some(ProviderType::Newznab));
        assert_eq!(ProviderType::parse("torznab"), Some(ProviderType::Torznab));
        assert_eq!(ProviderType::parse("other"), None);
        assert_eq!(parse_categories("7000#7030"), vec![7000, 7030]);
        assert_eq!(parse_categories("#7000, 7030, 7000"), vec![7000, 7030]);
        assert!(parse_categories("").is_empty());
        assert_eq!(
            remote_key(ProviderType::Torznab, "Tracker"),
            "torznab:Tracker"
        );
    }

    #[test]
    fn command_url_keeps_a_subpath_and_drops_an_api_suffix() {
        assert_eq!(
            command_url("http://mylar:8090/api", "listProviders", KEY, &[]).unwrap(),
            format!("http://mylar:8090/api?cmd=listProviders&apikey={KEY}")
        );
        let url = command_url(
            "http://host:8090/books/api/v1/",
            "addProvider",
            KEY,
            &[("name", "A B")],
        )
        .unwrap();
        assert!(
            url.starts_with("http://host:8090/books/api?cmd=addProvider&apikey="),
            "{url}"
        );
        assert!(url.contains("&name=A+B"), "{url}");
    }

    #[tokio::test]
    async fn each_book_app_lists_its_recorded_providers() {
        for (kind, cmd, fixture) in [
            (AppKind::Mylar3, "listProviders", MYLAR3),
            (AppKind::LazyLibrarian, "listNabProviders", LAZYLIBRARIAN),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("cmd", cmd))
                .and(query_param("apikey", KEY))
                .and(header("User-Agent", AGENT))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(fixture.as_bytes().to_vec(), "application/json"),
                )
                .expect(1)
                .mount(&server)
                .await;
            let indexers = book_client(&server, kind).indexers().await.unwrap();
            assert_eq!(indexers.len(), 2, "{kind:?}");
            let newznab = indexers
                .iter()
                .find(|item| item.provider_type == ProviderType::Newznab)
                .unwrap();
            assert_eq!(newznab.name, "Existing Newznab");
            assert_eq!(newznab.host, "https://newznab.example/api");
            assert_eq!(newznab.api_key, "existing-newznab-key");
            assert_eq!(newznab.categories, vec![7000, 7020]);
            assert!(newznab.enabled);
            let torznab = indexers
                .iter()
                .find(|item| item.provider_type == ProviderType::Torznab)
                .unwrap();
            assert_eq!(torznab.name, "Existing Torznab");
            assert_eq!(torznab.categories, vec![7000, 7030]);
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn add_update_and_delete_send_the_recorded_query_parameters() {
        let server = MockServer::start().await;
        let created = BookIndexer::new(
            ProviderType::Torznab,
            "Tracker",
            "http://unseenarr:7979/prowlarr/1/api",
            FEED_KEY,
            &[7030, 7000],
            true,
        );
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "addProvider"))
            .and(query_param("apikey", KEY))
            .and(query_param("name", "Tracker"))
            .and(query_param("providertype", "torznab"))
            .and(query_param("host", "http://unseenarr:7979/prowlarr/1/api"))
            .and(query_param("prov_apikey", FEED_KEY))
            .and(query_param("enabled", "true"))
            .and(query_param("categories", "7000,7030"))
            .and(header("User-Agent", AGENT))
            .respond_with(json_body(json!({"success": true, "data": "ok"})))
            .expect(1)
            .mount(&server)
            .await;
        let client = book_client(&server, AppKind::Mylar3);
        client.add_indexer(&created).await.unwrap();

        let mut current = created.clone();
        current.remote_id = Some(5);
        current.uid = Some("existing-uid".to_owned());
        let mut renamed = created.clone();
        renamed.name = "Tracker (Prowlarr)".to_owned();
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "changeProvider"))
            .and(query_param("prov_id", "5"))
            .and(query_param("altername", "Tracker (Prowlarr)"))
            .and(query_param("providertype", "torznab"))
            .and(query_param("prov_apikey", FEED_KEY))
            .and(query_param("categories", "7000,7030"))
            .respond_with(json_body(json!({"success": true, "data": "ok"})))
            .expect(1)
            .mount(&server)
            .await;
        client.update_indexer(&current, &renamed).await.unwrap();

        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("cmd", "delProvider"))
            .and(query_param("apikey", KEY))
            .and(query_param("name", "Tracker"))
            .and(query_param("providertype", "torznab"))
            .and(query_param("prov_id", "5"))
            .respond_with(json_body(json!({"success": true, "data": "ok"})))
            .expect(1)
            .mount(&server)
            .await;
        client.delete_indexer(&current).await.unwrap();
        server.verify().await;
    }

    #[test]
    fn book_indexer_debug_hides_the_api_key() {
        let indexer = BookIndexer::new(
            ProviderType::Torznab,
            "Tracker",
            "http://tracker.example/api",
            FEED_KEY,
            &[7030],
            true,
        );
        let text = format!("{indexer:?}");
        assert!(!text.contains(FEED_KEY), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
    }

    #[tokio::test]
    async fn lazylibrarian_envelopes_map_errors_and_hide_keys() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "addProvider"))
            .respond_with(json_body(json!({
                "Success": false,
                "Data": "",
                "Error": {"Code": 409, "Message": "Tracker Already Exists"}
            })))
            .mount(&server)
            .await;
        let client = book_client(&server, AppKind::LazyLibrarian);
        let indexer = BookIndexer::new(
            ProviderType::Torznab,
            "Tracker",
            "http://unseenarr:7979/prowlarr/1/api",
            FEED_KEY,
            &[7030],
            true,
        );
        assert_eq!(
            client.add_indexer(&indexer).await.unwrap_err(),
            SyncError::NameTaken
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "listNabProviders"))
            .respond_with(json_body(json!({
                "Success": false,
                "Data": "",
                "Error": {"Code": 401, "Message": "Incorrect API key"}
            })))
            .mount(&server)
            .await;
        assert_eq!(
            book_client(&server, AppKind::LazyLibrarian)
                .indexers()
                .await
                .unwrap_err(),
            SyncError::Unauthorized
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "delProvider"))
            .respond_with(json_body(json!({
                "Success": false,
                "Data": "",
                "Error": {"Code": 404, "Message": "Provider Tracker not found"}
            })))
            .mount(&server)
            .await;
        assert!(matches!(
            book_client(&server, AppKind::LazyLibrarian)
                .delete_indexer(&indexer)
                .await
                .unwrap_err(),
            SyncError::NotFound(_)
        ));

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "changeProvider"))
            .respond_with(json_body(json!({
                "Success": false,
                "Data": "",
                "Error": {"Code": 500, "Message": format!("{KEY} {FEED_KEY} failed")}
            })))
            .mount(&server)
            .await;
        let error = book_client(&server, AppKind::LazyLibrarian)
            .update_indexer(&indexer, &indexer)
            .await
            .unwrap_err();
        let text = error.to_string();
        assert!(!text.contains(KEY), "{text}");
        assert!(!text.contains(FEED_KEY), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
    }

    #[tokio::test]
    async fn mylar_errors_and_http_failures_map_without_leaking_keys() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "addProvider"))
            .respond_with(json_body(json!({
                "success": false,
                "error": {"code": 460, "message": "Tracker already exists as a provider."}
            })))
            .mount(&server)
            .await;
        let client = book_client(&server, AppKind::Mylar3);
        let indexer = BookIndexer::new(
            ProviderType::Torznab,
            "Tracker",
            "http://unseenarr:7979/prowlarr/1/api",
            FEED_KEY,
            &[7030],
            true,
        );
        assert_eq!(
            client.add_indexer(&indexer).await.unwrap_err(),
            SyncError::NameTaken
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "delProvider"))
            .respond_with(json_body(json!({
                "success": false,
                "error": {"code": 460, "message": "Cannot remove Tracker as a provider, as it does not exist"}
            })))
            .mount(&server)
            .await;
        assert!(matches!(
            book_client(&server, AppKind::Mylar3)
                .delete_indexer(&indexer)
                .await
                .unwrap_err(),
            SyncError::NotFound(_)
        ));

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "changeProvider"))
            .respond_with(json_body(json!({
                "success": false,
                "error": {"code": 460, "message": "Nothing to change for torznab provider Tracker. It does not exist as a torznab provider or nothing to change"}
            })))
            .mount(&server)
            .await;
        let error = book_client(&server, AppKind::Mylar3)
            .update_indexer(&indexer, &indexer)
            .await
            .unwrap_err();
        assert!(
            matches!(error, SyncError::Api { code: 460, .. }),
            "{error:?}"
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "listProviders"))
            .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .mount(&server)
            .await;
        assert_eq!(
            book_client(&server, AppKind::Mylar3)
                .indexers()
                .await
                .unwrap_err(),
            SyncError::Unauthorized
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "listProviders"))
            .respond_with(ResponseTemplate::new(500).set_body_string(format!("{KEY} broke")))
            .mount(&server)
            .await;
        let error = book_client(&server, AppKind::Mylar3)
            .indexers()
            .await
            .unwrap_err();
        let text = error.to_string();
        assert!(!text.contains(KEY), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
        assert!(text.contains("HTTP 500"), "{text}");
    }

    #[tokio::test]
    async fn timeout_is_reported_as_unavailable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("cmd", "listProviders"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(200))
                    .set_body_json(json!({"success": true, "data": {}})),
            )
            .mount(&server)
            .await;
        let client = book_client(&server, AppKind::Mylar3).with_timeout(Duration::from_millis(20));
        let error = client.indexers().await.unwrap_err();
        assert!(matches!(error, SyncError::Unavailable(_)), "{error}");
    }
}
