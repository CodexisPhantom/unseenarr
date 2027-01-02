//! Indexer sync clients for Sonarr, Radarr, Lidarr, Readarr, Whisparr,
//! Mylar3 and LazyLibrarian (ADR 0016, issues #733 and #734). Only the
//! indexer endpoints are written; every other request stays a GET that the
//! import clients own.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unseenarr_core::http::{OutboundClient, UrlError, check_url};
use url::Url;

use crate::{null_as_default, null_as_true};

const AGENT: &str = concat!("Unseenarr/", env!("CARGO_PKG_VERSION"));
const API_KEY_HEADER: &str = "X-Api-Key";

/// The companion apps indexer sync can write to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppKind {
    Radarr,
    Sonarr,
    Lidarr,
    Readarr,
    Whisparr,
    Mylar3,
    LazyLibrarian,
}

impl AppKind {
    pub const ALL: [Self; 7] = [
        Self::Radarr,
        Self::Sonarr,
        Self::Lidarr,
        Self::Readarr,
        Self::Whisparr,
        Self::Mylar3,
        Self::LazyLibrarian,
    ];

    pub const ARR: [Self; 5] = [
        Self::Radarr,
        Self::Sonarr,
        Self::Lidarr,
        Self::Readarr,
        Self::Whisparr,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "radarr" => Some(Self::Radarr),
            "sonarr" => Some(Self::Sonarr),
            "lidarr" => Some(Self::Lidarr),
            "readarr" => Some(Self::Readarr),
            "whisparr" => Some(Self::Whisparr),
            "mylar3" => Some(Self::Mylar3),
            "lazylibrarian" => Some(Self::LazyLibrarian),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Radarr => "radarr",
            Self::Sonarr => "sonarr",
            Self::Lidarr => "lidarr",
            Self::Readarr => "readarr",
            Self::Whisparr => "whisparr",
            Self::Mylar3 => "mylar3",
            Self::LazyLibrarian => "lazylibrarian",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Radarr => "Radarr",
            Self::Sonarr => "Sonarr",
            Self::Lidarr => "Lidarr",
            Self::Readarr => "Readarr",
            Self::Whisparr => "Whisparr",
            Self::Mylar3 => "Mylar3",
            Self::LazyLibrarian => "LazyLibrarian",
        }
    }

    /// Mylar3 and LazyLibrarian serve their provider commands from `/api` with
    /// query parameters, not from a versioned indexer endpoint.
    pub const fn is_book(self) -> bool {
        matches!(self, Self::Mylar3 | Self::LazyLibrarian)
    }

    /// The API version of the indexer endpoints. Lidarr and Readarr serve v1.
    pub const fn api_version(self) -> &'static str {
        match self {
            Self::Lidarr | Self::Readarr => "v1",
            Self::Radarr | Self::Sonarr | Self::Whisparr => "v3",
            Self::Mylar3 | Self::LazyLibrarian => "",
        }
    }

    /// Prowlarr's default sync categories for the app. Users can change them.
    pub const fn default_categories(self) -> &'static [i32] {
        match self {
            Self::Radarr => &[
                2000, 2010, 2020, 2030, 2040, 2045, 2050, 2060, 2070, 2080, 2090,
            ],
            Self::Sonarr => &[5000, 5010, 5020, 5030, 5040, 5045, 5050, 5070, 5090],
            Self::Lidarr => &[3000, 3010, 3030, 3040, 3050, 3060],
            Self::Readarr => &[3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060],
            Self::Whisparr => &[6000, 6010, 6020, 6030, 6040, 6045, 6050, 6070, 6080, 6090],
            Self::Mylar3 => &[7030],
            Self::LazyLibrarian => &[3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060],
        }
    }
}

/// Why an indexer endpoint call failed.
#[derive(Debug, PartialEq, Eq)]
pub enum SyncError {
    Url(UrlError),
    Unauthorized,
    NotFound(String),
    /// The app answered 400 with a name validation error.
    NameTaken,
    Status {
        status: u16,
        detail: String,
    },
    /// The app answered its own JSON error envelope.
    Api {
        code: i32,
        message: String,
    },
    InvalidResponse(String),
    Unavailable(String),
}

impl SyncError {
    /// Whether the failure concerns the whole app rather than one feed.
    pub fn stops_sync(&self) -> bool {
        matches!(
            self,
            Self::Url(_) | Self::Unauthorized | Self::Unavailable(_)
        )
    }
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(f, "{error}"),
            Self::Unauthorized => f.write_str("The app refused the API key"),
            Self::NameTaken => f.write_str("The app already has an indexer with this name"),
            Self::NotFound(endpoint) => {
                write!(f, "App endpoint `{endpoint}` was not found (HTTP 404)")
            }
            Self::Status { status, detail } if detail.is_empty() => {
                write!(f, "The app answered HTTP {status}")
            }
            Self::Status { status, detail } => {
                write!(f, "The app answered HTTP {status}: {detail}")
            }
            Self::Api { code, message } if message.is_empty() => {
                write!(f, "The app answered error {code}")
            }
            Self::Api { code, message } => {
                write!(f, "The app answered error {code}: {message}")
            }
            Self::InvalidResponse(reason) => write!(f, "unexpected app answer: {reason}"),
            Self::Unavailable(reason) => write!(f, "The app is not available: {reason}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<UrlError> for SyncError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

/// One configuration field of an app indexer, keeping every key it sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RemoteField {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: Value,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl RemoteField {
    fn order(&self) -> i64 {
        self.extra
            .get("order")
            .and_then(Value::as_i64)
            .unwrap_or(-1)
    }
}

/// An indexer resource of a companion app. Unknown fields are kept in `extra`
/// so an update sends back everything the user changed and Unseenarr does not
/// manage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct RemoteIndexer {
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub id: i32,
    #[serde(deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub fields: Vec<RemoteField>,
    #[serde(deserialize_with = "null_as_default")]
    pub implementation_name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub implementation: String,
    #[serde(deserialize_with = "null_as_default")]
    pub config_contract: String,
    #[serde(deserialize_with = "null_as_default")]
    pub info_link: String,
    #[serde(deserialize_with = "null_as_default")]
    pub tags: Vec<i32>,
    #[serde(default = "crate::default_true", deserialize_with = "null_as_true")]
    pub enable_rss: bool,
    #[serde(default = "crate::default_true", deserialize_with = "null_as_true")]
    pub enable_automatic_search: bool,
    #[serde(default = "crate::default_true", deserialize_with = "null_as_true")]
    pub enable_interactive_search: bool,
    pub supports_rss: bool,
    pub supports_search: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub protocol: String,
    #[serde(default = "default_priority")]
    pub priority: i32,
    pub download_client_id: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

fn default_priority() -> i32 {
    25
}

/// One managed field of an app indexer, with the metadata a new field needs.
struct FieldSpec {
    label: String,
    help_text: Option<&'static str>,
    kind: &'static str,
    advanced: bool,
    privacy: &'static str,
    is_float: bool,
}

fn field_spec(name: &str) -> FieldSpec {
    match name {
        "baseUrl" => FieldSpec {
            label: "URL".to_owned(),
            help_text: None,
            kind: "textbox",
            advanced: false,
            privacy: "normal",
            is_float: false,
        },
        "apiPath" => FieldSpec {
            label: "API Path".to_owned(),
            help_text: Some("Path to the api, usually /api"),
            kind: "textbox",
            advanced: true,
            privacy: "normal",
            is_float: false,
        },
        "apiKey" => FieldSpec {
            label: "API Key".to_owned(),
            help_text: None,
            kind: "textbox",
            advanced: false,
            privacy: "apiKey",
            is_float: false,
        },
        "categories" => FieldSpec {
            label: "Categories".to_owned(),
            help_text: None,
            kind: "select",
            advanced: false,
            privacy: "normal",
            is_float: false,
        },
        "animeCategories" => FieldSpec {
            label: "Anime Categories".to_owned(),
            help_text: None,
            kind: "select",
            advanced: false,
            privacy: "normal",
            is_float: false,
        },
        "minimumSeeders" => FieldSpec {
            label: "Minimum Seeders".to_owned(),
            help_text: None,
            kind: "number",
            advanced: true,
            privacy: "normal",
            is_float: false,
        },
        _ => FieldSpec {
            label: name.to_owned(),
            help_text: None,
            kind: "textbox",
            advanced: false,
            privacy: "normal",
            is_float: false,
        },
    }
}

impl RemoteIndexer {
    /// A new Torznab or Newznab resource with no fields yet.
    pub fn new(
        kind: AppKind,
        name: &str,
        implementation: &str,
        protocol: &str,
        enable_rss: bool,
        enable_automatic_search: bool,
        enable_interactive_search: bool,
    ) -> Self {
        let config_contract = match implementation {
            "Newznab" => "NewznabSettings",
            _ => "TorznabSettings",
        };
        let mut extra = BTreeMap::new();
        if matches!(kind, AppKind::Sonarr) {
            extra.insert(
                "seasonSearchMaximumSingleEpisodeAge".to_owned(),
                Value::from(0),
            );
        }
        Self {
            id: 0,
            name: name.to_owned(),
            fields: Vec::new(),
            implementation_name: implementation.to_owned(),
            implementation: implementation.to_owned(),
            config_contract: config_contract.to_owned(),
            info_link: format!(
                "https://wiki.servarr.com/{}/supported#{}",
                kind.as_str(),
                implementation.to_ascii_lowercase()
            ),
            tags: Vec::new(),
            enable_rss,
            enable_automatic_search,
            enable_interactive_search,
            supports_rss: true,
            supports_search: true,
            protocol: protocol.to_owned(),
            priority: 25,
            download_client_id: 0,
            extra,
        }
    }

    /// Looks up a configuration field by its name.
    pub fn field(&self, name: &str) -> Option<&RemoteField> {
        self.fields.iter().find(|field| field.name == name)
    }

    /// A field's value, when the field exists.
    pub fn field_value(&self, name: &str) -> Option<&Value> {
        self.field(name).map(|field| &field.value)
    }

    /// Sets a field's value, keeping the metadata of an existing field and
    /// adding a new field at the next order when it is missing.
    pub fn set_field(&mut self, name: &str, value: Value) {
        if let Some(field) = self.fields.iter_mut().find(|field| field.name == name) {
            field.value = value;
            return;
        }
        let order = self
            .fields
            .iter()
            .map(RemoteField::order)
            .max()
            .map_or(0, |order| order + 1);
        let spec = field_spec(name);
        let mut extra = BTreeMap::new();
        extra.insert("order".to_owned(), Value::from(order));
        extra.insert("label".to_owned(), Value::from(spec.label));
        if let Some(help_text) = spec.help_text {
            extra.insert("helpText".to_owned(), Value::from(help_text));
        }
        extra.insert("type".to_owned(), Value::from(spec.kind));
        extra.insert("advanced".to_owned(), Value::from(spec.advanced));
        extra.insert("privacy".to_owned(), Value::from(spec.privacy));
        extra.insert("isFloat".to_owned(), Value::from(spec.is_float));
        self.fields.push(RemoteField {
            name: name.to_owned(),
            value,
            extra,
        });
    }

    /// The text stored in a field, when it is a string.
    pub fn field_text(&self, name: &str) -> Option<&str> {
        self.field_value(name).and_then(Value::as_str)
    }

    /// The positive category ids stored in a field as a JSON array.
    pub fn field_categories(&self, name: &str) -> Option<Vec<i32>> {
        let values = self.field_value(name)?.as_array()?;
        let ids: Vec<i32> = values
            .iter()
            .filter_map(|value| value.as_i64())
            .filter_map(|value| i32::try_from(value).ok())
            .collect();
        Some(ids)
    }
}

/// A field value as a JSON array of category ids.
pub fn category_value(ids: &[i32]) -> Value {
    Value::Array(ids.iter().copied().map(Value::from).collect())
}

/// Normalises a user-entered app URL to `<origin>[<urlBase>]`, dropping an
/// `api`, `api/v1` or `api/v3` suffix, after the outbound URL check.
pub(crate) fn base(base_url: &str) -> Result<Url, UrlError> {
    let mut url = Url::parse(base_url.trim()).map_err(|_| UrlError::Invalid)?;
    check_url(&url)?;
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_owned();
    let lower = path.to_ascii_lowercase();
    let prefix = lower
        .strip_suffix("/api/v3")
        .or_else(|| lower.strip_suffix("/api/v1"))
        .or_else(|| lower.strip_suffix("/api"));
    let path = match prefix {
        Some(stripped) => path[..stripped.len()].to_owned(),
        None => path,
    };
    url.set_path(if path.is_empty() { "/" } else { &path });
    Ok(url)
}

/// Normalises a user-entered app URL to
/// `<origin>[<urlBase>]/api/<version>/<endpoint>`.
fn endpoint_url(base_url: &str, kind: AppKind, endpoint: &str) -> Result<String, UrlError> {
    let mut url = base(base_url)?;
    let path = url.path().trim_end_matches('/').to_owned();
    let endpoint = endpoint.trim_start_matches('/');
    let api = format!("api/{}", kind.api_version());
    if path == "/" || path.is_empty() {
        url.set_path(&format!("/{api}/{endpoint}"));
    } else {
        url.set_path(&format!("{path}/{api}/{endpoint}"));
    }
    Ok(url.into())
}

fn is_name_validation(body: &str) -> bool {
    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(body) {
        return items.iter().any(|item| {
            let field = item
                .get("propertyName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let code = item.get("errorCode").and_then(Value::as_str).unwrap_or("");
            field.eq_ignore_ascii_case("name") || code.eq_ignore_ascii_case("NameValidator")
        });
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("namevalidator")
        || (lower.contains("name")
            && (lower.contains("must be unique")
                || lower.contains("already exists")
                || lower.contains("already in use")))
}

fn snippet(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

fn unavailable(error: reqwest::Error) -> SyncError {
    SyncError::Unavailable(error.without_url().to_string())
}

/// Writes only the indexer endpoints of one companion app.
#[derive(Clone)]
pub struct IndexerSyncClient {
    http: OutboundClient,
    base_url: String,
    api_key: String,
    kind: AppKind,
    timeout: Option<Duration>,
}

impl fmt::Debug for IndexerSyncClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndexerSyncClient")
            .field("base_url", &self.base_url)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl IndexerSyncClient {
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

    fn scrub(&self, text: &str, body: Option<&RemoteIndexer>) -> String {
        let mut text = text.to_owned();
        let feed_key = body.and_then(|resource| resource.field_text("apiKey"));
        for key in [Some(self.api_key.as_str()), feed_key]
            .into_iter()
            .flatten()
        {
            if !key.is_empty() {
                text = text.replace(key, "[redacted]");
            }
        }
        text
    }

    async fn send(
        &self,
        method: reqwest::Method,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<&RemoteIndexer>,
    ) -> Result<reqwest::Response, SyncError> {
        let mut url = endpoint_url(&self.base_url, self.kind, endpoint)?;
        if !query.is_empty() {
            let mut parsed = Url::parse(&url).map_err(|_| UrlError::Invalid)?;
            {
                let mut pairs = parsed.query_pairs_mut();
                pairs.clear();
                for (name, value) in query {
                    pairs.append_pair(name, value);
                }
            }
            url = parsed.to_string();
        }
        let mut request = self
            .http
            .request(method, &url)?
            .header(API_KEY_HEADER, &self.api_key)
            .header(USER_AGENT, AGENT)
            .header(ACCEPT, "application/json");
        if let Some(body) = body {
            let bytes = serde_json::to_vec(body)
                .map_err(|error| SyncError::InvalidResponse(format!("request body: {error}")))?;
            request = request.header(CONTENT_TYPE, "application/json").body(bytes);
        }
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout);
        }
        let response = request.send().await.map_err(unavailable)?;
        match response.status() {
            status if status.is_success() => Ok(response),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SyncError::Unauthorized),
            StatusCode::NOT_FOUND => Err(SyncError::NotFound(endpoint.to_owned())),
            status => {
                let text = response.text().await.unwrap_or_default();
                if status == StatusCode::BAD_REQUEST && is_name_validation(&text) {
                    return Err(SyncError::NameTaken);
                }
                let scrubbed = self.scrub(&text, body);
                Err(SyncError::Status {
                    status: status.as_u16(),
                    detail: snippet(&scrubbed),
                })
            }
        }
    }

    async fn read_resource(
        &self,
        response: reqwest::Response,
        fallback: Option<&RemoteIndexer>,
        endpoint: &str,
    ) -> Result<RemoteIndexer, SyncError> {
        let bytes = response.bytes().await.map_err(unavailable)?;
        if bytes.is_empty() {
            return fallback
                .cloned()
                .ok_or_else(|| SyncError::InvalidResponse(format!("{endpoint}: empty answer")));
        }
        serde_json::from_slice(&bytes)
            .map_err(|error| SyncError::InvalidResponse(format!("{endpoint}: {error}")))
    }

    /// `GET /api/<version>/indexer`
    pub async fn indexers(&self) -> Result<Vec<RemoteIndexer>, SyncError> {
        let response = self
            .send(reqwest::Method::GET, "indexer", &[], None)
            .await?;
        let bytes = response.bytes().await.map_err(unavailable)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| SyncError::InvalidResponse(format!("indexer: {error}")))
    }

    /// Sends a create or update, retrying once with `forceSave=true` when
    /// the app refused a 400 validation error. A name validation error is
    /// not retried.
    async fn write_resource(
        &self,
        method: reqwest::Method,
        endpoint: &str,
        resource: &RemoteIndexer,
    ) -> Result<reqwest::Response, SyncError> {
        match self
            .send(method.clone(), endpoint, &[], Some(resource))
            .await
        {
            Err(SyncError::Status { status: 400, .. }) => {
                self.send(method, endpoint, &[("forceSave", "true")], Some(resource))
                    .await
            }
            other => other,
        }
    }

    /// `POST /api/<version>/indexer`
    pub async fn create_indexer(
        &self,
        resource: &RemoteIndexer,
    ) -> Result<RemoteIndexer, SyncError> {
        let response = self
            .write_resource(reqwest::Method::POST, "indexer", resource)
            .await?;
        self.read_resource(response, None, "indexer").await
    }

    /// `PUT /api/<version>/indexer/{id}`
    pub async fn update_indexer(
        &self,
        resource: &RemoteIndexer,
    ) -> Result<RemoteIndexer, SyncError> {
        let endpoint = format!("indexer/{}", resource.id);
        let response = self
            .write_resource(reqwest::Method::PUT, &endpoint, resource)
            .await?;
        self.read_resource(response, Some(resource), &endpoint)
            .await
    }

    /// `DELETE /api/<version>/indexer/{id}`
    pub async fn delete_indexer(&self, id: i32) -> Result<(), SyncError> {
        let endpoint = format!("indexer/{id}");
        self.send(reqwest::Method::DELETE, &endpoint, &[], None)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const RADARR: &str = include_str!("../../../fixtures/indexer_sync/radarr.json");
    const SONARR: &str = include_str!("../../../fixtures/indexer_sync/sonarr.json");
    const LIDARR: &str = include_str!("../../../fixtures/indexer_sync/lidarr.json");
    const READARR: &str = include_str!("../../../fixtures/indexer_sync/readarr.json");
    const WHISPARR: &str = include_str!("../../../fixtures/indexer_sync/whisparr.json");

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn fixture(kind: AppKind) -> &'static str {
        match kind {
            AppKind::Radarr => RADARR,
            AppKind::Sonarr => SONARR,
            AppKind::Lidarr => LIDARR,
            AppKind::Readarr => READARR,
            AppKind::Whisparr => WHISPARR,
            AppKind::Mylar3 | AppKind::LazyLibrarian => {
                panic!("book apps have their own fixtures")
            }
        }
    }

    fn client(server: &MockServer, kind: AppKind) -> IndexerSyncClient {
        IndexerSyncClient::new(OutboundClient::new().unwrap(), &server.uri(), KEY, kind)
    }

    fn json_ok(body: &str, status: u16) -> ResponseTemplate {
        ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
    }

    #[test]
    fn app_kinds_name_their_api_version_and_defaults() {
        for kind in AppKind::ALL {
            assert_eq!(AppKind::parse(kind.as_str()), Some(kind));
            assert!(!kind.default_categories().is_empty());
        }
        assert_eq!(AppKind::Radarr.api_version(), "v3");
        assert_eq!(AppKind::Sonarr.api_version(), "v3");
        assert_eq!(AppKind::Whisparr.api_version(), "v3");
        assert_eq!(AppKind::Lidarr.api_version(), "v1");
        assert_eq!(AppKind::Readarr.api_version(), "v1");
        assert!(AppKind::Mylar3.is_book());
        assert!(AppKind::LazyLibrarian.is_book());
        assert!(!AppKind::Radarr.is_book());
        assert_eq!(AppKind::parse("mylar3"), Some(AppKind::Mylar3));
        assert_eq!(
            AppKind::parse("lazylibrarian"),
            Some(AppKind::LazyLibrarian)
        );
        assert_eq!(AppKind::Mylar3.default_categories(), &[7030]);
        assert_eq!(
            AppKind::LazyLibrarian.default_categories(),
            &[3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060]
        );
        assert_eq!(AppKind::parse("other"), None);
    }

    #[test]
    fn endpoint_url_strips_any_api_suffix_and_uses_the_app_version() {
        assert_eq!(
            endpoint_url("http://radarr:7878", AppKind::Radarr, "indexer").unwrap(),
            "http://radarr:7878/api/v3/indexer"
        );
        assert_eq!(
            endpoint_url(
                "http://lidarr:8686/lidarr/api/v1/",
                AppKind::Lidarr,
                "indexer/2"
            )
            .unwrap(),
            "http://lidarr:8686/lidarr/api/v1/indexer/2"
        );
        assert_eq!(
            endpoint_url("http://readarr:8787/api/v3", AppKind::Readarr, "indexer").unwrap(),
            "http://readarr:8787/api/v1/indexer"
        );
    }

    #[tokio::test]
    async fn each_app_lists_its_recorded_indexers() {
        for kind in AppKind::ARR {
            let server = MockServer::start().await;
            let expected = format!("/api/{}/indexer", kind.api_version());
            Mock::given(method("GET"))
                .and(path(expected.clone()))
                .and(header("X-Api-Key", KEY))
                .respond_with(json_ok(fixture(kind), 200))
                .expect(1)
                .mount(&server)
                .await;
            let indexers = client(&server, kind).indexers().await.unwrap();
            assert_eq!(indexers.len(), 1);
            assert_eq!(indexers[0].id, 4);
            assert_eq!(indexers[0].name, "Existing Tracker");
            assert_eq!(indexers[0].priority, 40);
            assert_eq!(
                indexers[0].field_text("baseUrl"),
                Some("https://tracker.example/api")
            );
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn create_update_and_delete_send_the_managed_resource() {
        let server = MockServer::start().await;
        let mut resource = RemoteIndexer::new(
            AppKind::Radarr,
            "Tracker",
            "Torznab",
            "torrent",
            true,
            false,
            true,
        );
        resource.set_field("baseUrl", Value::from("http://unseenarr:7979/prowlarr/1/"));
        resource.set_field("apiPath", Value::from("/api"));
        resource.set_field("apiKey", Value::from("feed-key"));
        resource.set_field("categories", category_value(&[2000]));
        let mut created = resource.clone();
        created.id = 12;
        Mock::given(method("POST"))
            .and(path("/api/v3/indexer"))
            .and(body_json(&resource))
            .respond_with(json_ok(&serde_json::to_string(&created).unwrap(), 201))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server, AppKind::Radarr);
        let saved = client.create_indexer(&resource).await.unwrap();
        assert_eq!(saved.id, 12);

        created.priority = 45;
        let mut updated = created.clone();
        updated.name = "Renamed".to_owned();
        Mock::given(method("PUT"))
            .and(path("/api/v3/indexer/12"))
            .and(body_json(&updated))
            .respond_with(json_ok(&serde_json::to_string(&updated).unwrap(), 202))
            .expect(1)
            .mount(&server)
            .await;
        let answer = client.update_indexer(&updated).await.unwrap();
        assert_eq!(answer.name, "Renamed");
        assert_eq!(answer.priority, 45);

        Mock::given(method("DELETE"))
            .and(path("/api/v3/indexer/12"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        client.delete_indexer(12).await.unwrap();
        server.verify().await;
    }

    #[tokio::test]
    async fn unknown_fields_survive_a_round_trip_and_errors_hide_the_key() {
        let raw = r#"{
            "id": 7,
            "name": "Ours",
            "fields": [{"order": 0, "name": "baseUrl", "value": "http://x", "type": "textbox", "extra": 1}],
            "implementation": "Torznab",
            "configContract": "TorznabSettings",
            "protocol": "torrent",
            "priority": 33,
            "enableRss": true,
            "enableAutomaticSearch": true,
            "enableInteractiveSearch": true,
            "downloadClientId": 4,
            "tags": [9],
            "presets": [{"keep": true}],
            "message": {"message": "keep", "type": "warning"}
        }"#;
        let mut parsed: RemoteIndexer = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.id, 7);
        assert_eq!(parsed.priority, 33);
        assert_eq!(parsed.extra.get("presets"), Some(&json!([{"keep": true}])));
        parsed.set_field("baseUrl", Value::from("http://y"));
        let out = serde_json::to_value(&parsed).unwrap();
        assert_eq!(out["priority"], 33);
        assert_eq!(out["downloadClientId"], 4);
        assert_eq!(out["tags"], json!([9]));
        assert_eq!(out["presets"], json!([{"keep": true}]));
        assert_eq!(out["message"]["message"], "keep");
        assert_eq!(out["fields"][0]["extra"], 1);
        assert_eq!(out["fields"][0]["value"], "http://y");

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/indexer"))
            .respond_with(ResponseTemplate::new(401).set_body_string("bad"))
            .mount(&server)
            .await;
        let error = client(&server, AppKind::Radarr)
            .indexers()
            .await
            .unwrap_err();
        assert_eq!(error, SyncError::Unauthorized);

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/indexer"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string(format!("response echoes {KEY} in body")),
            )
            .mount(&server)
            .await;
        let error = client(&server, AppKind::Radarr)
            .indexers()
            .await
            .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("[redacted]"), "{text}");
        assert!(!text.contains(KEY), "{text}");
    }

    #[tokio::test]
    async fn errors_scrub_keys_before_truncating_and_hide_the_feed_key() {
        let feed_key = "feed-secret-key-abcdefghijklmnop";
        let mut resource = RemoteIndexer::new(
            AppKind::Radarr,
            "Tracker",
            "Torznab",
            "torrent",
            true,
            true,
            true,
        );
        resource.id = 12;
        resource.set_field("apiKey", Value::from(feed_key));
        let server = MockServer::start().await;
        let body = format!("{} {KEY} {feed_key} tail", "x".repeat(60));
        Mock::given(method("PUT"))
            .and(path("/api/v3/indexer/12"))
            .respond_with(ResponseTemplate::new(400).set_body_string(body))
            .mount(&server)
            .await;
        let error = client(&server, AppKind::Radarr)
            .update_indexer(&resource)
            .await
            .unwrap_err();
        let text = error.to_string();
        assert!(!text.contains(KEY), "{text}");
        assert!(!text.contains("feed-secret"), "{text}");
        assert!(!text.contains("abcdef"), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
    }
}
