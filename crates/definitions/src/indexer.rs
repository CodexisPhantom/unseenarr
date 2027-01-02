//! Run Cardigann definition searches through the core indexer trait (issue
//! #710, docs/08-integrations.md).
//!
//! The engine builds requests from `search.paths`, `search.inputs`, `$raw`,
//! headers, `keywordsfilters` and `queryseparator`, selects paths by category,
//! checks `error` blocks, and maps rows to releases. It supports public
//! definitions only; logins and download-page resolution are later issues.
//! Every request, redirect and download URL must match the allowlist built
//! from the chosen base URL, the definition and user settings.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use chrono::{DateTime, Datelike, FixedOffset, Utc};
use encoding_rs::Encoding;
use indexmap::IndexMap;
use reqwest::header::{
    CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LOCATION, REFERER, USER_AGENT,
};
use reqwest::{Method, Response, StatusCode};
use url::Url;

use unseenarr_core::http::{
    MAX_RESPONSE_BYTES, OutboundClient, RequestPacer, UrlError, check_url, retry_after,
};
use unseenarr_core::indexer::{
    Caps as IndexerCaps, Category, DownloadedRelease, FeedMode, FeedPage, Indexer, IndexerError,
    IndexerRelease, MovieQuery, PageRequest, TvQuery,
};
use unseenarr_core::qbittorrent::magnet_hash;
use unseenarr_core::scoring::Protocol;
use unseenarr_core::seed_obligation::{parse_minimum_ratio, parse_seed_time_seconds};

use crate::FORBIDDEN_HEADERS;
use crate::categories::{CategoryMap, build_caps};
use crate::filters::{FilterEngine, TemplateExpander, url_encode_encoded};
use crate::model::{
    Before, Definition, Download, Filter, IndexerType, InfoHash, SearchPath, SettingField,
    SettingType, is_secret_name,
};
use crate::response::{PageFormat, ParsedRow, ReadResponse, ResponseError, ResponseReader};
use crate::template::{DownloadUri, Escape, Template, TemplateContext, Today, Value, url_encode};

/// Most HTTP requests one search, test or download operation may make.
const MAX_REQUESTS_PER_OPERATION: usize = 20;
/// Longest wait a definition's `requestDelay` may add between requests.
const MAX_REQUEST_DELAY: Duration = Duration::from_secs(10);
/// Most time `requestDelay` may add inside one operation.
const MAX_REQUEST_DELAY_TOTAL: Duration = Duration::from_secs(60);
/// Longest request URL accepted.
const MAX_URL_BYTES: usize = 8 * 1024;
/// Most redirects followed for one request.
const MAX_REDIRECTS: usize = 5;
/// Definition-supplied header limits from ADR 0016.
const MAX_HEADERS: usize = 16;
const MAX_HEADER_NAME_BYTES: usize = 64;
const MAX_HEADER_VALUE_BYTES: usize = 1024;
const MAX_HEADERS_TOTAL_BYTES: usize = 8 * 1024;

const DEFAULT_USER_AGENT: &str = concat!("Unseenarr/", env!("CARGO_PKG_VERSION"));

const FLAG_HALFLEECH: i32 = 2;
const FLAG_DOUBLE_UPLOAD: i32 = 4;
const FLAG_INTERNAL: i32 = 32;
const FLAG_FREELEECH_75: i32 = 256;
const FLAG_FREELEECH_25: i32 = 512;

/// One allowed scheme, host and port.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl Origin {
    fn from_url(url: &Url) -> Option<Self> {
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let host = url.host_str()?.to_ascii_lowercase();
        Some(Self {
            scheme: url.scheme().to_ascii_lowercase(),
            host,
            port: url.port_or_known_default(),
        })
    }

    fn matches(&self, url: &Url) -> bool {
        Origin::from_url(url).is_some_and(|other| other == *self)
    }

    fn label(&self) -> String {
        match self.port {
            Some(port) => format!("{}://{}:{port}", self.scheme, self.host),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }
}

/// Hosts and ports the engine may contact for one indexer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostAllowlist {
    entries: Vec<Origin>,
}

impl HostAllowlist {
    fn insert(&mut self, origin: Origin) {
        if !self.entries.contains(&origin) {
            self.entries.push(origin);
        }
    }

    /// True when `url` matches an allowlist entry.
    #[must_use]
    pub fn allows(&self, url: &Url) -> bool {
        self.entries.iter().any(|entry| entry.matches(url))
    }

    /// The allowed origins as text, for display.
    #[must_use]
    pub fn allowed_origins(&self) -> Vec<String> {
        self.entries.iter().map(Origin::label).collect()
    }
}

fn is_private_or_loopback_literal(url: &Url) -> bool {
    use std::net::IpAddr;
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Some(url::Host::Ipv6(ip)) => match ip.to_canonical() {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
            IpAddr::V6(ip) => {
                ip.is_loopback()
                    || ip.is_unicast_link_local()
                    || (ip.segments()[0] & 0xfe00) == 0xfc00
            }
        },
        _ => false,
    }
}

fn render_template(
    source: &str,
    context: &TemplateContext,
    escape: Escape,
) -> Result<String, String> {
    if !source.contains("{{") {
        return Ok(source.to_owned());
    }
    let template = Template::parse(source).map_err(|error| error.to_string())?;
    template
        .render_with(context, escape)
        .map_err(|error| error.to_string())
}

fn setting_text(field: &SettingField, settings: &HashMap<String, String>) -> String {
    settings
        .get(&field.name)
        .cloned()
        .or_else(|| field.default.clone())
        .unwrap_or_default()
}

fn parse_checkbox(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

fn select_setting(field: &SettingField, settings: &HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = field.options.keys().collect();
    keys.sort();
    if keys.is_empty() {
        return setting_text(field, settings);
    }
    let raw = settings
        .get(&field.name)
        .filter(|value| !value.trim().is_empty());
    let choose = |value: &str| -> Option<String> {
        let trimmed = value.trim();
        if let Some(key) = keys.iter().find(|key| key.as_str() == trimmed) {
            return Some((*key).clone());
        }
        if let Ok(index) = trimmed.parse::<usize>()
            && let Some(key) = keys.get(index)
        {
            return Some((*key).clone());
        }
        None
    };
    if let Some(raw) = raw
        && let Some(selected) = choose(raw)
    {
        return selected;
    }
    if let Some(default) = field.default.as_deref()
        && let Some(selected) = choose(default)
    {
        return selected;
    }
    keys[0].clone()
}

fn now_utc_offset() -> DateTime<FixedOffset> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        });
    DateTime::from_timestamp(seconds, 0)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .fixed_offset()
}

fn build_context(
    definition: &Definition,
    site_link: &Url,
    settings: &HashMap<String, String>,
) -> (TemplateContext, Vec<String>) {
    let now = now_utc_offset();
    let mut context = TemplateContext::new();
    context.set_config("sitelink", site_link.as_str());
    context.today = Today::new(now.year().to_string());
    let mut secrets = Vec::new();
    for field in &definition.settings {
        let value = match field.setting_type {
            SettingType::Info
            | SettingType::InfoCategory8000
            | SettingType::InfoCookie
            | SettingType::InfoFlareSolverr
            | SettingType::InfoUserAgent => continue,
            SettingType::Text | SettingType::Password => setting_text(field, settings),
            SettingType::Checkbox => {
                let selected = parse_checkbox(&setting_text(field, settings));
                context.set_config(field.name.clone(), selected);
                continue;
            }
            SettingType::Select => select_setting(field, settings),
        };
        if field.is_secret() && !value.is_empty() && !secrets.contains(&value) {
            secrets.push(value.clone());
        }
        context.set_config(field.name.clone(), value);
    }
    for (name, value) in settings {
        if is_secret_name(name) && !value.is_empty() && !secrets.contains(value) {
            secrets.push(value.clone());
        }
    }
    (context, secrets)
}

fn resolve_site_link(definition: &Definition, base_url: &str) -> Result<(Url, bool), String> {
    let chosen = base_url.trim();
    let use_definition = chosen.is_empty()
        || definition
            .legacy_links
            .iter()
            .any(|link| link.trim().trim_end_matches('/') == chosen.trim_end_matches('/'));
    let selected = if use_definition {
        definition.links.first().map(String::as_str)
    } else {
        Some(chosen)
    };
    let Some(selected) = selected else {
        return Err("the definition has no base URL".to_owned());
    };
    let url =
        Url::parse(selected.trim()).map_err(|_| format!("`{selected}` is not a valid base URL"))?;
    check_url(&url)
        .map_err(|error| format!("the base URL `{selected}` is not allowed: {error}"))?;
    Ok((url, !use_definition))
}

fn add_url_origin(
    url: &Url,
    allowlist: &mut HostAllowlist,
    private_origins: &[Origin],
    from_user: bool,
) {
    if check_url(url).is_err() {
        return;
    }
    let Some(origin) = Origin::from_url(url) else {
        return;
    };
    if !from_user && is_private_or_loopback_literal(url) && !private_origins.contains(&origin) {
        return;
    }
    allowlist.insert(origin);
}

fn scan_absolute_urls(
    text: &str,
    context: &TemplateContext,
    allowlist: &mut HostAllowlist,
    private_origins: &[Origin],
    from_user: bool,
) {
    let rendered = render_template(text, context, Escape::None).unwrap_or_else(|_| text.to_owned());
    let mut index = 0_usize;
    while index < rendered.len() {
        let rest = &rendered[index..];
        let http = rest.find("http://");
        let https = rest.find("https://");
        let relative = match (http, https) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(left), None) => Some(left),
            (None, Some(right)) => Some(right),
            (None, None) => None,
        };
        let Some(relative) = relative else {
            break;
        };
        let candidate = &rest[relative..];
        let end = candidate
            .find(|character: char| {
                character.is_whitespace()
                    || matches!(character, '"' | '\'' | '<' | '>' | ')' | ']' | ',' | ';')
            })
            .unwrap_or(candidate.len());
        if let Ok(url) = Url::parse(&candidate[..end]) {
            add_url_origin(&url, allowlist, private_origins, from_user);
        }
        index += relative + end.max(1);
    }
}

fn build_allowlist(
    definition: &Definition,
    site_link: &Url,
    user_base: bool,
    settings: &HashMap<String, String>,
    context: &TemplateContext,
) -> Result<HostAllowlist, IndexerError> {
    let name = definition_name(definition);
    let base_origin = Origin::from_url(site_link).ok_or_else(|| {
        IndexerError::Definition(format!("{name}: the base URL must be http or https"))
    })?;
    let mut private_origins = Vec::new();
    if user_base {
        private_origins.push(base_origin.clone());
    }
    let mut allowlist = HostAllowlist::default();
    if user_base || !is_private_or_loopback_literal(site_link) {
        allowlist.insert(base_origin);
    }
    for value in settings.values() {
        if let Ok(url) = Url::parse(value.trim())
            && let Some(origin) = Origin::from_url(&url)
            && !private_origins.contains(&origin)
        {
            private_origins.push(origin);
        }
    }
    for value in settings.values() {
        scan_absolute_urls(value, context, &mut allowlist, &private_origins, true);
    }
    let search = &definition.search;
    for path in &search.paths {
        let rendered = render_template(&path.path, context, Escape::None)
            .unwrap_or_else(|_| path.path.clone());
        if rendered.contains("://") {
            scan_absolute_urls(&rendered, context, &mut allowlist, &private_origins, false);
        } else if let Ok(resolved) = site_link.join(rendered.trim()) {
            add_url_origin(&resolved, &mut allowlist, &private_origins, false);
        }
        for value in path.inputs.values() {
            scan_absolute_urls(value, context, &mut allowlist, &private_origins, false);
        }
    }
    for value in search.inputs.values() {
        scan_absolute_urls(value, context, &mut allowlist, &private_origins, false);
    }
    for values in search.headers.values() {
        for value in values {
            scan_absolute_urls(value, context, &mut allowlist, &private_origins, false);
        }
    }
    if let Some(download) = &definition.download {
        if let Some(before) = &download.before {
            if let Some(path) = &before.path {
                scan_absolute_urls(path, context, &mut allowlist, &private_origins, false);
            }
            for value in before.inputs.values() {
                scan_absolute_urls(value, context, &mut allowlist, &private_origins, false);
            }
        }
        for values in download.headers.values() {
            for value in values {
                scan_absolute_urls(value, context, &mut allowlist, &private_origins, false);
            }
        }
    }
    Ok(allowlist)
}

fn definition_name(definition: &Definition) -> String {
    if definition.name.trim().is_empty() {
        definition.id.clone()
    } else {
        definition.name.clone()
    }
}

struct ContextExpander<'a>(&'a TemplateContext);

impl TemplateExpander for ContextExpander<'_> {
    fn expand(&self, template: &str) -> Result<String, String> {
        let parsed = Template::parse(template).map_err(|error| error.to_string())?;
        parsed.render(self.0).map_err(|error| error.to_string())
    }
}

fn apply_keywords_filters(
    name: &str,
    definition_id: &str,
    filters: &[Filter],
    input: &str,
    context: &TemplateContext,
    now: DateTime<FixedOffset>,
) -> Result<String, IndexerError> {
    if filters.is_empty() {
        return Ok(input.to_owned());
    }
    let mut engine = FilterEngine::new(definition_id.to_owned()).with_now(now);
    engine
        .apply_filters_with(input, filters, &ContextExpander(context))
        .map_err(|error| IndexerError::Definition(format!("{name}: {error}")))
}

#[derive(Debug, Clone)]
enum SearchKind<'a> {
    Movie(&'a MovieQuery),
    Tv(&'a TvQuery),
    Text {
        query: &'a str,
        categories: &'a [i32],
    },
    Feed {
        categories: &'a [i32],
        mode: FeedMode,
    },
}

impl SearchKind<'_> {
    fn categories(&self) -> &[i32] {
        match self {
            Self::Movie(query) => &query.categories,
            Self::Tv(query) => &query.categories,
            Self::Text { categories, .. } | Self::Feed { categories, .. } => categories,
        }
    }

    fn query_type(&self) -> &'static str {
        match self {
            Self::Movie(_) => "movie",
            Self::Tv(_) => "tvsearch",
            Self::Text { .. } => "search",
            Self::Feed { mode, .. } => match mode {
                FeedMode::Movie => "movie",
                FeedMode::Tv => "tvsearch",
                FeedMode::Music => "music",
                FeedMode::Book => "book",
                FeedMode::Auto | FeedMode::Search => "search",
            },
        }
    }

    fn match_query(&self) -> Option<String> {
        match self {
            Self::Movie(query) => non_empty(&query.title),
            Self::Tv(query) => non_empty(&query.title),
            Self::Text { query, .. } => non_empty(query),
            Self::Feed { .. } => None,
        }
    }
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn imdb_ids(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let short = trimmed.strip_prefix("tt").unwrap_or(trimmed).trim();
    if short.is_empty() {
        return None;
    }
    Some((format!("tt{short}"), short.to_owned()))
}

fn tv_episode_string(season: Option<u16>, episode: Option<u16>) -> Option<String> {
    let season = season.filter(|season| *season != 0)?;
    Some(match episode {
        Some(episode) => format!("S{season:02}E{episode:02}"),
        None => format!("S{season:02}"),
    })
}

/// Joins request pairs. Like Prowlarr, only values are encoded, so a name such
/// as `cat%5B%5D` from a definition is not encoded twice.
fn encode_pairs(
    pairs: &[(String, String)],
    separator: &str,
    encoding: &'static Encoding,
) -> String {
    let mut encoded = String::new();
    for (index, (key, value)) in pairs.iter().enumerate() {
        if index > 0 {
            encoded.push_str(separator);
        }
        encoded.push_str(key);
        encoded.push('=');
        encoded.push_str(&url_encode_encoded(value, encoding));
    }
    encoded
}

/// State shared by the requests of one operation.
#[derive(Debug, Default)]
struct Operation {
    sends: usize,
    logical: usize,
    delay_spent: Duration,
}

impl Operation {
    fn begin(&mut self, name: &str, definition_delay: Duration) -> Result<(), IndexerError> {
        if self.sends >= MAX_REQUESTS_PER_OPERATION {
            return Err(IndexerError::Definition(format!(
                "{name}: the definition made more than {MAX_REQUESTS_PER_OPERATION} requests in one operation"
            )));
        }
        if self.logical > 0 {
            let next = self.delay_spent.saturating_add(definition_delay);
            if next > MAX_REQUEST_DELAY_TOTAL {
                return Err(IndexerError::Definition(format!(
                    "{name}: requestDelay exceeded {} seconds in one operation",
                    MAX_REQUEST_DELAY_TOTAL.as_secs()
                )));
            }
            self.delay_spent = next;
        }
        self.logical += 1;
        self.sends += 1;
        Ok(())
    }

    fn hop(&mut self, name: &str) -> Result<(), IndexerError> {
        if self.sends >= MAX_REQUESTS_PER_OPERATION {
            return Err(IndexerError::Definition(format!(
                "{name}: the definition made more than {MAX_REQUESTS_PER_OPERATION} requests in one operation"
            )));
        }
        self.sends += 1;
        Ok(())
    }
}

struct PreparedRequest {
    method: Method,
    url: Url,
    headers: HeaderMap,
    body: Option<String>,
    secrets: Vec<String>,
}

struct DownloadRequest<'a> {
    url: &'a Url,
    context: &'a TemplateContext,
    headers: &'a HeaderMap,
    secrets: &'a [String],
}

struct HttpAnswer {
    status: StatusCode,
    retry_after: Option<Duration>,
    body: Vec<u8>,
    url: Url,
}

enum Fetched {
    Http(HttpAnswer),
    Magnet(String),
}

fn select_path_categories(path: &SearchPath, mapped: &[String]) -> Option<Vec<String>> {
    if path.categories.is_empty() || mapped.is_empty() {
        return Some(mapped.to_vec());
    }
    let has_intersect = mapped
        .iter()
        .any(|category| path.categories.contains(category));
    let negated = path.categories.first().is_some_and(|first| first == "!");
    let include = if negated {
        !has_intersect
    } else {
        has_intersect
    };
    if !include {
        return None;
    }
    Some(
        mapped
            .iter()
            .filter(|category| path.categories.contains(*category))
            .cloned()
            .collect(),
    )
}

fn origin_label(url: &Url) -> String {
    Origin::from_url(url).map_or_else(|| url.scheme().to_owned(), |origin| origin.label())
}

fn redirect_keeps_headers(from: &Url, to: &Url) -> bool {
    let (Some(from_origin), Some(to_origin)) = (Origin::from_url(from), Origin::from_url(to))
    else {
        return false;
    };
    if from_origin == to_origin {
        return true;
    }
    // core/src/http.rs keeps credentials on an HTTP to HTTPS upgrade of the
    // same host on the default ports.
    from_origin.scheme == "http"
        && to_origin.scheme == "https"
        && from_origin.host == to_origin.host
        && from_origin.port == Some(80)
        && to_origin.port == Some(443)
}

fn cross_origin_headers(headers: &HeaderMap) -> HeaderMap {
    let mut kept = HeaderMap::new();
    for name in [USER_AGENT, CONTENT_TYPE] {
        if let Some(value) = headers.get(&name) {
            kept.insert(name, value.clone());
        }
    }
    kept
}

fn query_secret_values(url: &Url) -> Vec<String> {
    let mut values = Vec::new();
    if let Some(query) = url.query() {
        for pair in query.split(['&', ';']) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            if is_secret_name(name) && !value.is_empty() {
                values.push(value.to_owned());
            }
        }
    }
    for (name, value) in url.query_pairs() {
        if is_secret_name(&name) && !value.is_empty() {
            values.push(value.into_owned());
        }
    }
    values
}

fn scrub_text(text: &str, secrets: &[String], url: &Url, body: Option<&str>) -> String {
    let mut values: Vec<String> = secrets.to_vec();
    values.extend(query_secret_values(url));
    if let Some(body) = body {
        for (name, value) in url::form_urlencoded::parse(body.as_bytes()) {
            if is_secret_name(&name) && !value.is_empty() {
                values.push(value.into_owned());
            }
        }
    }
    values.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    values.dedup();
    let mut redacted = text.to_owned();
    for secret in &values {
        if !secret.is_empty() {
            redacted = redacted.replace(secret.as_str(), "[redacted]");
        }
    }
    redacted
}

fn snippet(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

fn parse_count(value: &str) -> Option<u32> {
    let digits: String = value.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let number: u64 = digits.parse().ok()?;
    let number = if number >= 5_000_000 { 0 } else { number };
    u32::try_from(number).ok()
}

fn parse_size(value: &str) -> Option<u64> {
    let trimmed = value.trim().replace('\u{a0}', " ");
    if trimmed.is_empty() {
        return None;
    }
    let split = trimmed
        .find(|character: char| {
            !(character.is_ascii_digit() || character == '.' || character == ',')
        })
        .unwrap_or(trimmed.len());
    let number: f64 = trimmed[..split].replace(',', "").parse().ok()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    let unit = trimmed[split..].trim().to_ascii_uppercase();
    let multiplier: f64 = match unit.as_str() {
        "" | "B" | "BYTES" => 1.0,
        "KB" | "KIB" | "K" => 1024.0,
        "MB" | "MIB" | "M" => 1024.0 * 1024.0,
        "GB" | "GIB" | "G" => 1024.0 * 1024.0 * 1024.0,
        "TB" | "TIB" | "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "PB" | "PIB" | "P" => 1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = number * multiplier;
    if bytes.is_finite() && (0.0..=u64::MAX as f64).contains(&bytes) {
        Some(bytes.round() as u64)
    } else {
        None
    }
}

fn resolve_link(base: &Url, value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("magnet:") {
        return Some(trimmed.to_owned());
    }
    let url = base.join(trimmed).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

fn parse_request_method(raw: Option<&str>, name: &str) -> Result<Method, IndexerError> {
    match raw.map(str::trim).filter(|method| !method.is_empty()) {
        None => Ok(Method::GET),
        Some(method) if method.eq_ignore_ascii_case("get") => Ok(Method::GET),
        Some(method) if method.eq_ignore_ascii_case("post") => Ok(Method::POST),
        Some(other) => Err(IndexerError::Definition(format!(
            "{name}: unsupported request method `{other}`"
        ))),
    }
}

fn append_query_pairs(
    url: &mut Url,
    pairs: &[(String, String)],
    separator: &str,
    encoding: &'static Encoding,
) {
    if pairs.is_empty() {
        return;
    }
    let encoded = encode_pairs(pairs, separator, encoding);
    let existing = url.query().unwrap_or("").to_owned();
    let query = if existing.is_empty() {
        encoded
    } else if existing.ends_with('&') || existing.ends_with(';') {
        format!("{existing}{encoded}")
    } else {
        format!("{existing}{separator}{encoded}")
    };
    url.set_query(Some(&query));
}

fn push_category(categories: &mut Vec<u32>, id: u32) {
    if !categories.contains(&id) {
        categories.push(id);
    }
}

fn push_flag(flags: &mut Vec<i32>, flag: i32) {
    if !flags.contains(&flag) {
        flags.push(flag);
    }
}

fn parse_digits_i32(value: &str) -> Option<i32> {
    let digits: String = value.chars().filter(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn raw_item_count(read: &ReadResponse) -> u32 {
    let count = read
        .rows
        .len()
        .saturating_add(read.skipped_rows.len())
        .saturating_add(read.dropped_rows);
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// A Cardigann definition implementation of [`Indexer`].
pub struct DefinitionIndexer {
    definition: Definition,
    name: String,
    site_link: Url,
    allowlist: HostAllowlist,
    context: TemplateContext,
    secrets: Vec<String>,
    http: OutboundClient,
    min_delay: Duration,
    definition_delay: Duration,
    pacer: RequestPacer,
    timeout: Option<Duration>,
    category_map: CategoryMap,
    encoding: &'static Encoding,
    now: DateTime<FixedOffset>,
}

impl DefinitionIndexer {
    /// Builds a definition indexer for a public definition. `base_url` is
    /// the user's chosen tracker URL, or empty to use the definition's first
    /// link. `settings` holds user-supplied setting values by name.
    pub fn new(
        definition: Definition,
        base_url: &str,
        settings: &HashMap<String, String>,
        http: OutboundClient,
        min_delay: Duration,
        pacer: RequestPacer,
    ) -> Result<Self, IndexerError> {
        let name = definition_name(&definition);
        let encoding =
            Encoding::for_label(definition.encoding.trim().as_bytes()).ok_or_else(|| {
                IndexerError::Definition(format!(
                    "{name}: unknown encoding `{}`",
                    definition.encoding.trim()
                ))
            })?;
        let (site_link, user_base) = resolve_site_link(&definition, base_url)
            .map_err(|reason| IndexerError::Definition(format!("{name}: {reason}")))?;
        let definition_delay = match definition.request_delay {
            Some(delay) if delay.is_finite() && delay > 0.0 => {
                Duration::from_secs_f64(delay.min(MAX_REQUEST_DELAY.as_secs_f64()))
            }
            _ => Duration::ZERO,
        };
        let (context, secrets) = build_context(&definition, &site_link, settings);
        let allowlist = build_allowlist(&definition, &site_link, user_base, settings, &context)?;
        let category_map = CategoryMap::from_definition(&definition);
        let now = now_utc_offset();
        Ok(Self {
            definition,
            name,
            site_link,
            allowlist,
            context,
            secrets,
            http,
            min_delay,
            definition_delay,
            pacer,
            timeout: None,
            category_map,
            encoding,
            now,
        })
    }

    /// Overrides the default error name, for example with the saved indexer's
    /// name instead of the definition's name.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        if !name.trim().is_empty() {
            self.name = name;
        }
        self
    }

    /// Sets the request timeout for every request of this indexer.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// The origins this indexer may contact.
    #[must_use]
    pub fn allowlist(&self) -> &HostAllowlist {
        &self.allowlist
    }

    fn all_secrets(&self, prepared: &PreparedRequest) -> Vec<String> {
        let mut secrets = self.secrets.clone();
        secrets.extend(prepared.secrets.iter().cloned());
        secrets.extend(query_secret_values(&prepared.url));
        secrets
    }

    fn response_error(
        &self,
        error: &ResponseError,
        prepared: &PreparedRequest,
        url: &Url,
    ) -> IndexerError {
        let message = scrub_text(
            &error.to_string(),
            &self.all_secrets(prepared),
            url,
            prepared.body.as_deref(),
        );
        IndexerError::Definition(format!("{}: {message}", self.name))
    }

    fn query_context(
        &self,
        kind: &SearchKind<'_>,
        page: PageRequest,
    ) -> Result<(TemplateContext, Option<String>), IndexerError> {
        let mut context = self.context.clone();
        context.set_query("Type", kind.query_type());
        let standard_categories: Vec<String> =
            kind.categories().iter().map(i32::to_string).collect();
        context.set_query("Categories", Value::List(standard_categories));
        if let Some(limit) = page.limit {
            context.set_query("Limit", limit.to_string());
        }
        if page.offset > 0 {
            context.set_query("Offset", page.offset.to_string());
        }
        match kind {
            SearchKind::Movie(query) => {
                if let Some(title) = non_empty(&query.title) {
                    context.set_query("Q", title);
                }
                if let Some(year) = query.year {
                    context.set_query("Year", year.to_string());
                }
                if let Some(raw) = query.imdb_id.as_deref()
                    && let Some((full, short)) = imdb_ids(raw)
                {
                    context.set_query("IMDBID", full);
                    context.set_query("IMDBIDShort", short);
                }
                if let Some(id) = query.tmdb_id {
                    context.set_query("TMDBID", id.to_string());
                }
            }
            SearchKind::Tv(query) => {
                if let Some(title) = non_empty(&query.title) {
                    context.set_query("Q", title);
                }
                if let Some(season) = query.season {
                    context.set_query("Season", season.to_string());
                }
                if let Some(episode) = query.episode {
                    context.set_query("Ep", episode.to_string());
                }
                if let Some(episode) = tv_episode_string(query.season, query.episode) {
                    context.set_query("Episode", episode);
                }
                if let Some(raw) = query.imdb_id.as_deref()
                    && let Some((full, short)) = imdb_ids(raw)
                {
                    context.set_query("IMDBID", full);
                    context.set_query("IMDBIDShort", short);
                }
                if let Some(id) = query.tvdb_id {
                    context.set_query("TVDBID", id.to_string());
                }
                if let Some(id) = query.tmdb_id {
                    context.set_query("TMDBID", id.to_string());
                }
            }
            SearchKind::Text { query, .. } => {
                if let Some(query) = non_empty(query) {
                    context.set_query("Q", query);
                }
            }
            SearchKind::Feed { .. } => {}
        }
        let query_text = |key: &str| -> Option<String> {
            match context.query.get(key) {
                Some(Value::String(value)) if !value.trim().is_empty() => Some(value.clone()),
                _ => None,
            }
        };
        let mut tokens = Vec::new();
        for key in ["Q", "Series", "Movie", "Year"] {
            if let Some(value) = query_text(key) {
                tokens.push(value);
            }
        }
        if let Some(value) = query_text("Episode") {
            tokens.push(value);
        }
        let keywords = tokens.join(" ");
        context.set_query("Keywords", keywords.clone());
        context.keywords = keywords.clone();
        let filtered = apply_keywords_filters(
            &self.name,
            &self.definition.id,
            &self.definition.search.keywords_filters,
            &keywords,
            &context,
            self.now,
        )?;
        context.keywords = filtered;
        Ok((context, kind.match_query()))
    }

    fn build_headers(
        &self,
        custom: &IndexMap<String, Vec<String>>,
        context: &TemplateContext,
    ) -> Result<(HeaderMap, Vec<String>), IndexerError> {
        if custom.len() > MAX_HEADERS {
            return Err(IndexerError::Definition(format!(
                "{}: the definition has more than {MAX_HEADERS} headers",
                self.name
            )));
        }
        let mut headers = HeaderMap::new();
        let mut secrets = Vec::new();
        let mut total = 0_usize;
        let mut user_agent = None;
        for (name, values) in custom {
            let name = name.trim();
            if name.is_empty() {
                return Err(IndexerError::Definition(format!(
                    "{}: a header name is empty",
                    self.name
                )));
            }
            if name.len() > MAX_HEADER_NAME_BYTES {
                return Err(IndexerError::Definition(format!(
                    "{}: header `{name}` is longer than {MAX_HEADER_NAME_BYTES} bytes",
                    self.name
                )));
            }
            if FORBIDDEN_HEADERS
                .iter()
                .any(|forbidden| name.eq_ignore_ascii_case(forbidden))
            {
                return Err(IndexerError::Definition(format!(
                    "{}: header `{name}` is not allowed",
                    self.name
                )));
            }
            let raw = values.first().map(String::as_str).unwrap_or("");
            let value = render_template(raw, context, Escape::None).map_err(|error| {
                IndexerError::Definition(format!("{}: header `{name}`: {error}", self.name))
            })?;
            if value.len() > MAX_HEADER_VALUE_BYTES {
                return Err(IndexerError::Definition(format!(
                    "{}: header `{name}` is longer than {MAX_HEADER_VALUE_BYTES} bytes",
                    self.name
                )));
            }
            total = total.saturating_add(name.len()).saturating_add(value.len());
            if total > MAX_HEADERS_TOTAL_BYTES {
                return Err(IndexerError::Definition(format!(
                    "{}: definition headers exceed {MAX_HEADERS_TOTAL_BYTES} bytes",
                    self.name
                )));
            }
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                IndexerError::Definition(format!("{}: header `{name}` is not valid", self.name))
            })?;
            if name.eq_ignore_ascii_case("user-agent") {
                user_agent = Some(value);
                continue;
            }
            let header_value = HeaderValue::from_str(&value).map_err(|_| {
                IndexerError::Definition(format!(
                    "{}: header `{name}` has an invalid value",
                    self.name
                ))
            })?;
            if headers.insert(header_name, header_value).is_some() {
                return Err(IndexerError::Definition(format!(
                    "{}: header `{name}` is repeated",
                    self.name
                )));
            }
            if is_secret_name(name) && !value.is_empty() {
                secrets.push(value);
            }
        }
        let candidate = user_agent
            .or_else(|| match context.config.get("useragent") {
                Some(Value::String(value)) if !value.trim().is_empty() => {
                    Some(value.trim().to_owned())
                }
                _ => None,
            })
            .unwrap_or_else(|| DEFAULT_USER_AGENT.to_owned());
        let user_agent = if candidate.to_ascii_lowercase().contains("prowlarr") {
            tracing::warn!(
                indexer = %self.name,
                "refusing a definition User-Agent that names Prowlarr"
            );
            DEFAULT_USER_AGENT.to_owned()
        } else {
            candidate
        };
        let header_value = HeaderValue::from_str(&user_agent).map_err(|_| {
            IndexerError::Definition(format!(
                "{}: the User-Agent is not a valid header value",
                self.name
            ))
        })?;
        headers.insert(USER_AGENT, header_value);
        Ok((headers, secrets))
    }

    fn check_allowed(&self, url: &Url) -> Result<(), IndexerError> {
        if !self.allowlist.allows(url) {
            return Err(IndexerError::Definition(format!(
                "{}: the request to {} is not allowed by this definition",
                self.name,
                origin_label(url)
            )));
        }
        check_url(url).map_err(|error| {
            IndexerError::Definition(format!(
                "{}: the request to {} is not allowed: {error}",
                self.name,
                origin_label(url)
            ))
        })
    }

    fn build_request(
        &self,
        path: &SearchPath,
        context: &TemplateContext,
    ) -> Result<PreparedRequest, IndexerError> {
        let rendered = render_template(&path.path, context, Escape::UrlPath).map_err(|error| {
            IndexerError::Definition(format!("{}: path template: {error}", self.name))
        })?;
        if rendered.trim().is_empty() {
            return Err(IndexerError::Definition(format!(
                "{}: the search path rendered empty",
                self.name
            )));
        }
        let mut url = self.site_link.join(rendered.trim()).map_err(|_| {
            IndexerError::Definition(format!(
                "{}: the search path `{rendered}` is not a valid URL",
                self.name
            ))
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(IndexerError::Definition(format!(
                "{}: only http and https search paths are allowed",
                self.name
            )));
        }
        let method = parse_request_method(path.method.as_deref(), &self.name)?;
        let mut pairs = Vec::new();
        let mut inputs_list: Vec<&IndexMap<String, String>> = Vec::new();
        if path.inherit_inputs {
            inputs_list.push(&self.definition.search.inputs);
        }
        inputs_list.push(&path.inputs);
        for inputs in inputs_list {
            for (key, value) in inputs {
                if key == "$raw" {
                    let raw = render_template(value, context, Escape::Url).map_err(|error| {
                        IndexerError::Definition(format!("{}: input `$raw`: {error}", self.name))
                    })?;
                    for part in raw.split('&') {
                        let (key, value) = part.split_once('=').unwrap_or((part, ""));
                        if key.is_empty() {
                            continue;
                        }
                        pairs.push((key.to_owned(), value.to_owned()));
                    }
                } else {
                    let rendered =
                        render_template(value, context, Escape::None).map_err(|error| {
                            IndexerError::Definition(format!(
                                "{}: input `{key}`: {error}",
                                self.name
                            ))
                        })?;
                    if !rendered.trim().is_empty() || self.definition.search.allow_empty_inputs {
                        pairs.push((key.clone(), rendered));
                    }
                }
            }
        }
        let mut body = None;
        match method {
            Method::GET => {
                if !pairs.is_empty() {
                    let encoded = encode_pairs(&pairs, &path.query_separator, self.encoding);
                    let existing = url.query().unwrap_or("").to_owned();
                    let query = if existing.is_empty() {
                        encoded
                    } else if existing.ends_with('&') || existing.ends_with(';') {
                        format!("{existing}{encoded}")
                    } else {
                        format!("{existing}{}{encoded}", path.query_separator)
                    };
                    url.set_query(Some(&query));
                }
            }
            Method::POST => {
                body = Some(encode_pairs(&pairs, "&", self.encoding));
            }
            _ => {}
        }
        if url.as_str().len() > MAX_URL_BYTES {
            return Err(IndexerError::Definition(format!(
                "{}: the request URL is longer than {MAX_URL_BYTES} bytes",
                self.name
            )));
        }
        self.check_allowed(&url)?;
        let (mut headers, secrets) =
            self.build_headers(&self.definition.search.headers, context)?;
        if method == Method::POST && !headers.contains_key(CONTENT_TYPE) {
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            );
        }
        Ok(PreparedRequest {
            method,
            url,
            headers,
            body,
            secrets,
        })
    }

    async fn send_http(
        &self,
        method: &Method,
        url: &Url,
        headers: &HeaderMap,
        body: Option<&str>,
        secrets: &[String],
    ) -> Result<Response, IndexerError> {
        let mut request = self
            .http
            .manual_request(method.clone(), url.as_str())
            .map_err(IndexerError::Url)?;
        request = request.headers(headers.clone());
        if let Some(body) = body {
            request = request.body(body.to_owned());
        }
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout);
        }
        request.send().await.map_err(|error| {
            IndexerError::Unavailable(scrub_text(
                &error.without_url().to_string(),
                secrets,
                url,
                body,
            ))
        })
    }

    async fn read_body(
        &self,
        mut response: Response,
        secrets: &[String],
        url: &Url,
        body: Option<&str>,
    ) -> Result<Vec<u8>, IndexerError> {
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(IndexerError::Unavailable(format!(
                "{}: the answer is larger than {} MiB",
                self.name,
                MAX_RESPONSE_BYTES / (1024 * 1024)
            )));
        }
        let mut bytes = Vec::new();
        loop {
            let chunk = response.chunk().await.map_err(|error| {
                IndexerError::Unavailable(scrub_text(
                    &error.without_url().to_string(),
                    secrets,
                    url,
                    body,
                ))
            })?;
            let Some(chunk) = chunk else {
                return Ok(bytes);
            };
            if bytes
                .len()
                .checked_add(chunk.len())
                .is_none_or(|length| length > MAX_RESPONSE_BYTES)
            {
                return Err(IndexerError::Unavailable(format!(
                    "{}: the answer is larger than {} MiB",
                    self.name,
                    MAX_RESPONSE_BYTES / (1024 * 1024)
                )));
            }
            bytes.extend_from_slice(&chunk);
        }
    }

    async fn fetch_url(
        &self,
        prepared: &PreparedRequest,
        follow_redirect: bool,
        allow_magnet: bool,
        operation: &mut Operation,
    ) -> Result<Fetched, IndexerError> {
        operation.begin(&self.name, self.definition_delay)?;
        let effective_delay = self.min_delay.max(self.definition_delay);
        self.pacer.wait(effective_delay).await;
        let mut current_url = prepared.url.clone();
        let mut current_method = prepared.method.clone();
        let mut current_headers = prepared.headers.clone();
        let mut current_body = prepared.body.clone();
        let mut hops = 0_usize;
        loop {
            let response = self
                .send_http(
                    &current_method,
                    &current_url,
                    &current_headers,
                    current_body.as_deref(),
                    &prepared.secrets,
                )
                .await?;
            let status = response.status();
            let retry_after = retry_after(response.headers());
            if status.is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::trim)
                    .filter(|location| !location.is_empty())
                    .map(str::to_owned);
                if let Some(location) = location.as_deref()
                    && location.starts_with("magnet:")
                {
                    if allow_magnet {
                        return Ok(Fetched::Magnet(location.to_owned()));
                    }
                    return Err(IndexerError::Definition(format!(
                        "{}: the indexer redirected the request to a magnet link",
                        self.name
                    )));
                }
                if !follow_redirect {
                    return Ok(Fetched::Http(HttpAnswer {
                        status,
                        retry_after,
                        body: Vec::new(),
                        url: current_url,
                    }));
                }
                let Some(location) = location else {
                    return Err(IndexerError::Definition(format!(
                        "{}: the indexer answered a redirect without a Location header",
                        self.name
                    )));
                };
                if hops >= MAX_REDIRECTS {
                    return Err(IndexerError::Definition(format!(
                        "{}: too many redirects",
                        self.name
                    )));
                }
                let next_url = current_url.join(&location).map_err(|_| {
                    IndexerError::Definition(format!(
                        "{}: the redirect target is not a valid URL",
                        self.name
                    ))
                })?;
                self.check_allowed(&next_url)?;
                if current_url.scheme() == "https" && next_url.scheme() != "https" {
                    return Err(IndexerError::Definition(format!(
                        "{}: the redirect downgrades HTTPS to HTTP",
                        self.name
                    )));
                }
                let status_code = status.as_u16();
                let next_method = if status_code == 303
                    || (matches!(status_code, 301 | 302) && current_method == Method::POST)
                {
                    Method::GET
                } else {
                    current_method.clone()
                };
                let mut next_headers = if redirect_keeps_headers(&current_url, &next_url) {
                    current_headers.clone()
                } else {
                    cross_origin_headers(&current_headers)
                };
                let next_body = if next_method == Method::POST {
                    current_body.clone()
                } else {
                    None
                };
                if next_body.is_none() {
                    next_headers.remove(CONTENT_TYPE);
                }
                current_url = next_url;
                current_method = next_method;
                current_headers = next_headers;
                current_body = next_body;
                hops += 1;
                operation.hop(&self.name)?;
                continue;
            }
            let body = self
                .read_body(
                    response,
                    &prepared.secrets,
                    &current_url,
                    current_body.as_deref(),
                )
                .await?;
            return Ok(Fetched::Http(HttpAnswer {
                status,
                retry_after,
                body,
                url: current_url,
            }));
        }
    }

    fn download_context(&self, download_url: &Url) -> TemplateContext {
        let mut context = self.context.clone();
        context.download_uri = Some(DownloadUri::from_url(download_url));
        context
    }

    fn build_download_headers(
        &self,
        context: &TemplateContext,
    ) -> Result<(HeaderMap, Vec<String>), IndexerError> {
        let custom = self
            .definition
            .download
            .as_ref()
            .map(|download| &download.headers)
            .filter(|headers| !headers.is_empty())
            .unwrap_or(&self.definition.search.headers);
        self.build_headers(custom, context)
    }

    fn check_download_status(
        &self,
        prepared: &PreparedRequest,
        answer: &HttpAnswer,
    ) -> Result<(), IndexerError> {
        match answer.status.as_u16() {
            429 => Err(IndexerError::RateLimited {
                retry_after: answer.retry_after,
            }),
            401 | 403 => Err(IndexerError::ApiKey),
            _ if answer.status.is_success() => Ok(()),
            status => {
                let text = String::from_utf8_lossy(&answer.body);
                let description = scrub_text(
                    &snippet(&text),
                    &self.all_secrets(prepared),
                    &answer.url,
                    None,
                );
                Err(IndexerError::HttpStatus {
                    status,
                    description,
                    retry_after: answer.retry_after,
                })
            }
        }
    }

    async fn fetch_document(
        &self,
        url: &Url,
        headers: &HeaderMap,
        secrets: &[String],
        operation: &mut Operation,
    ) -> Result<(PreparedRequest, HttpAnswer), IndexerError> {
        let prepared = PreparedRequest {
            method: Method::GET,
            url: url.clone(),
            headers: headers.clone(),
            body: None,
            secrets: secrets.to_vec(),
        };
        self.check_allowed(url)?;
        match self.fetch_url(&prepared, true, false, operation).await? {
            Fetched::Http(answer) => {
                self.check_download_status(&prepared, &answer)?;
                Ok((prepared, answer))
            }
            Fetched::Magnet(_) => Err(IndexerError::Definition(format!(
                "{}: the download page redirected to a magnet link",
                self.name
            ))),
        }
    }

    async fn fetch_release_target(
        &self,
        url: Url,
        method: Method,
        headers: &HeaderMap,
        secrets: &[String],
        operation: &mut Operation,
    ) -> Result<DownloadedRelease, IndexerError> {
        let prepared = PreparedRequest {
            method,
            url: url.clone(),
            headers: headers.clone(),
            body: None,
            secrets: secrets.to_vec(),
        };
        self.check_allowed(&url)?;
        match self.fetch_url(&prepared, true, true, operation).await? {
            Fetched::Magnet(link) => Ok(DownloadedRelease::Magnet(link)),
            Fetched::Http(answer) => {
                self.check_download_status(&prepared, &answer)?;
                Ok(DownloadedRelease::File(answer.body))
            }
        }
    }

    fn scrub_download_text(&self, text: &str, request: &DownloadRequest<'_>) -> String {
        let mut secrets = self.secrets.clone();
        secrets.extend(request.secrets.iter().cloned());
        scrub_text(text, &secrets, request.url, None)
    }

    fn build_before_request(
        &self,
        before: &Before,
        path: &str,
        base: &Url,
        request: &DownloadRequest<'_>,
    ) -> Result<PreparedRequest, IndexerError> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(IndexerError::Definition(format!(
                "{}: download.before path rendered empty",
                self.name
            )));
        }
        let mut url = base.join(trimmed).map_err(|_| {
            let scrubbed = self.scrub_download_text(trimmed, request);
            IndexerError::Definition(format!(
                "{}: download.before path `{scrubbed}` is not a valid URL",
                self.name
            ))
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(IndexerError::Definition(format!(
                "{}: only http and https before paths are allowed",
                self.name
            )));
        }
        let method = parse_request_method(before.method.as_deref(), &self.name)?;
        let mut pairs = Vec::new();
        for (key, value) in &before.inputs {
            let rendered =
                render_template(value, request.context, Escape::None).map_err(|error| {
                    IndexerError::Definition(format!(
                        "{}: download.before input `{key}`: {error}",
                        self.name
                    ))
                })?;
            pairs.push((key.clone(), rendered));
        }
        let mut body = None;
        match method {
            Method::GET => {
                append_query_pairs(&mut url, &pairs, &before.query_separator, self.encoding)
            }
            Method::POST => {
                body = Some(encode_pairs(&pairs, "&", self.encoding));
            }
            _ => {}
        }
        if url.as_str().len() > MAX_URL_BYTES {
            return Err(IndexerError::Definition(format!(
                "{}: the request URL is longer than {MAX_URL_BYTES} bytes",
                self.name
            )));
        }
        self.check_allowed(&url)?;
        let same_origin = redirect_keeps_headers(request.url, &url);
        let mut request_headers = if same_origin {
            request.headers.clone()
        } else {
            cross_origin_headers(request.headers)
        };
        if method == Method::POST && !request_headers.contains_key(CONTENT_TYPE) {
            request_headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            );
        }
        if same_origin {
            let referer = HeaderValue::from_str(request.url.as_str()).map_err(|_| {
                IndexerError::Definition(format!(
                    "{}: the download URL is not a valid Referer header",
                    self.name
                ))
            })?;
            request_headers.insert(REFERER, referer);
        }
        Ok(PreparedRequest {
            method,
            url,
            headers: request_headers,
            body,
            secrets: request.secrets.to_vec(),
        })
    }

    async fn run_before(
        &self,
        before: &Before,
        request: &DownloadRequest<'_>,
        operation: &mut Operation,
    ) -> Result<(PreparedRequest, HttpAnswer), IndexerError> {
        let (path, base) = if let Some(path) = before.path.as_deref() {
            let rendered =
                render_template(path, request.context, Escape::None).map_err(|error| {
                    IndexerError::Definition(format!(
                        "{}: download.before.path template: {error}",
                        self.name
                    ))
                })?;
            let trimmed = rendered.trim().to_owned();
            if trimmed.is_empty() {
                return Err(IndexerError::Definition(format!(
                    "{}: download.before path rendered empty",
                    self.name
                )));
            }
            (trimmed, &self.site_link)
        } else if let Some(field) = &before.path_selector {
            let (prepared, answer) = self
                .fetch_document(request.url, request.headers, request.secrets, operation)
                .await?;
            let reader = ResponseReader::new(&self.definition, request.context).with_now(self.now);
            let value = reader
                .select_html_field(field, &answer.body, "download.before.pathselector")
                .map_err(|error| self.response_error(&error, &prepared, &answer.url))?;
            match value
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
            {
                Some(value) => (value, request.url),
                None => {
                    return Err(IndexerError::Definition(format!(
                        "{}: download.before.pathselector did not match",
                        self.name
                    )));
                }
            }
        } else {
            return Err(IndexerError::Definition(format!(
                "{}: download.before has no path",
                self.name
            )));
        };
        let prepared = self.build_before_request(before, &path, base, request)?;
        match self.fetch_url(&prepared, true, false, operation).await? {
            Fetched::Http(answer) => {
                self.check_download_status(&prepared, &answer)?;
                Ok((prepared, answer))
            }
            Fetched::Magnet(_) => Err(IndexerError::Definition(format!(
                "{}: the download.before request redirected to a magnet link",
                self.name
            ))),
        }
    }

    async fn resolve_infohash(
        &self,
        infohash: &InfoHash,
        before: Option<&(PreparedRequest, HttpAnswer)>,
        request: &DownloadRequest<'_>,
        operation: &mut Operation,
    ) -> Result<DownloadedRelease, IndexerError> {
        let hash_field = infohash.hash.as_ref().ok_or_else(|| {
            IndexerError::Definition(format!(
                "{}: download.infohash has no hash selector",
                self.name
            ))
        })?;
        let title_field = infohash.title.as_ref().ok_or_else(|| {
            IndexerError::Definition(format!(
                "{}: download.infohash has no title selector",
                self.name
            ))
        })?;
        let hash_from_before = infohash.use_before_response || hash_field.use_before_response;
        let title_from_before = infohash.use_before_response || title_field.use_before_response;
        if (hash_from_before || title_from_before) && before.is_none() {
            return Err(IndexerError::Definition(format!(
                "{}: download.infohash needs a before response, but there is none",
                self.name
            )));
        }
        let fresh = if hash_from_before && title_from_before {
            None
        } else {
            Some(
                self.fetch_document(request.url, request.headers, request.secrets, operation)
                    .await?,
            )
        };
        let reader = ResponseReader::new(&self.definition, request.context).with_now(self.now);
        let (hash_prepared, hash_answer) = if hash_from_before {
            before.expect("a before response was checked above")
        } else {
            fresh.as_ref().expect("a fresh response was fetched above")
        };
        let hash = reader
            .select_html_field(hash_field, &hash_answer.body, "download.infohash.hash")
            .map_err(|error| self.response_error(&error, hash_prepared, &hash_answer.url))?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                IndexerError::Definition(format!(
                    "{}: download.infohash hash selector did not match",
                    self.name
                ))
            })?;
        let valid_hash = (hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            || (hash.len() == 32
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_alphabetic() || (b'2'..=b'7').contains(&byte)));
        if !valid_hash {
            return Err(IndexerError::Definition(format!(
                "{}: download.infohash hash is not a 40-character hex or 32-character base32 infohash",
                self.name
            )));
        }
        let (title_prepared, title_answer) = if title_from_before {
            before.expect("a before response was checked above")
        } else {
            fresh.as_ref().expect("a fresh response was fetched above")
        };
        let title = reader
            .select_html_field(title_field, &title_answer.body, "download.infohash.title")
            .map_err(|error| self.response_error(&error, title_prepared, &title_answer.url))?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                IndexerError::Definition(format!(
                    "{}: download.infohash title selector did not match",
                    self.name
                ))
            })?;
        Ok(DownloadedRelease::Magnet(format!(
            "magnet:?xt=urn:btih:{}&dn={}",
            hash.to_ascii_lowercase(),
            url_encode(&title)
        )))
    }

    async fn resolve_selectors(
        &self,
        download: &Download,
        request: &DownloadRequest<'_>,
        operation: &mut Operation,
    ) -> Result<DownloadedRelease, IndexerError> {
        let (prepared, answer) = self
            .fetch_document(request.url, request.headers, request.secrets, operation)
            .await?;
        let resolved = {
            let reader = ResponseReader::new(&self.definition, request.context).with_now(self.now);
            let mut resolved = None;
            for (index, selector) in download.selectors.iter().enumerate() {
                let label = format!("download.selectors[{index}]");
                let outcome = reader
                    .select_html_block(selector, &answer.body, &label)
                    .map_err(|error| self.response_error(&error, &prepared, &answer.url))?;
                let Some(value) = outcome else {
                    continue;
                };
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Some(link) = resolve_link(request.url, trimmed) else {
                    continue;
                };
                resolved = Some(link);
                break;
            }
            resolved
        };
        let Some(link) = resolved else {
            return Err(IndexerError::Definition(format!(
                "{}: no download selector matched the download page",
                self.name
            )));
        };
        if link.starts_with("magnet:") {
            return Ok(DownloadedRelease::Magnet(link));
        }
        let target = Url::parse(&link).map_err(|_| {
            IndexerError::Definition(format!(
                "{}: the download selector matched an invalid link",
                self.name
            ))
        })?;
        self.check_allowed(&target)?;
        let method = parse_request_method(download.method.as_deref(), &self.name)?;
        let headers = if redirect_keeps_headers(request.url, &target) {
            request.headers.clone()
        } else {
            cross_origin_headers(request.headers)
        };
        self.fetch_release_target(target, method, &headers, request.secrets, operation)
            .await
    }

    fn row_to_release(&self, row: &ParsedRow, search_url: &Url) -> Option<IndexerRelease> {
        let mut title = String::new();
        let mut description = String::new();
        let mut categories: Vec<u32> = Vec::new();
        let mut download_url = None;
        let mut magnet_url = None;
        let mut info_hash = None;
        let mut size = None;
        let mut seeders = None;
        let mut leechers = None;
        let mut published = None;
        let mut files = None;
        let mut grabs = None;
        let mut imdb_id = None;
        let mut tmdb_id = None;
        let mut poster = None;
        let mut indexer_flags: Vec<i32> = Vec::new();
        let mut minimum_ratio = None;
        let mut minimum_seed_time_seconds = None;
        for (full_name, value) in &row.fields {
            let (base, modifiers) = match full_name.split_once('|') {
                Some((base, rest)) => (base, rest.split('|').collect::<Vec<_>>()),
                None => (full_name.as_str(), Vec::new()),
            };
            match base {
                "title" => {
                    if modifiers.contains(&"append") {
                        title.push_str(value);
                    } else {
                        title.clone_from(value);
                    }
                }
                "description" => {
                    if modifiers.contains(&"append") {
                        description.push_str(value);
                    } else {
                        description.clone_from(value);
                    }
                }
                "category" | "categorydesc" => {
                    let mut mapped = Vec::new();
                    for part in value
                        .split(',')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                    {
                        let found = if base == "category" {
                            self.category_map.map_tracker_category(part)
                        } else {
                            self.category_map.map_tracker_category_desc(part)
                        };
                        mapped.extend(found.into_iter().map(|category: Category| category.id));
                    }
                    if !mapped.is_empty() {
                        if modifiers.contains(&"noappend") {
                            categories.clear();
                        }
                        for id in mapped {
                            push_category(&mut categories, id);
                        }
                    }
                }
                "download" => {
                    let trimmed = value.trim();
                    if !trimmed.is_empty() {
                        if trimmed.starts_with("magnet:") {
                            magnet_url = Some(trimmed.to_owned());
                        } else if let Some(resolved) = resolve_link(search_url, trimmed) {
                            download_url = Some(resolved);
                        }
                    }
                }
                "magnet" => {
                    let trimmed = value.trim();
                    if !trimmed.is_empty() {
                        magnet_url = Some(trimmed.to_owned());
                    }
                }
                "infohash" => {
                    let trimmed = value.trim().to_ascii_lowercase();
                    if !trimmed.is_empty() {
                        info_hash = Some(trimmed);
                    }
                }
                "size" => size = parse_size(value),
                "leechers" => leechers = parse_count(value),
                "seeders" => seeders = parse_count(value),
                "date" => {
                    published = crate::filters::parse_unknown_date(value, self.now)
                        .map(|date| date.with_timezone(&Utc));
                }
                "files" => files = parse_count(value),
                "grabs" => grabs = parse_count(value),
                "downloadvolumefactor" => {
                    if let Ok(factor) = value.trim().parse::<f64>() {
                        if factor == 0.0 {
                            push_flag(&mut indexer_flags, 1);
                        } else if factor == 0.25 {
                            push_flag(&mut indexer_flags, FLAG_FREELEECH_75);
                        } else if factor == 0.5 {
                            push_flag(&mut indexer_flags, FLAG_HALFLEECH);
                        } else if factor == 0.75 {
                            push_flag(&mut indexer_flags, FLAG_FREELEECH_25);
                        }
                    }
                }
                "uploadvolumefactor" => {
                    if value
                        .trim()
                        .parse::<f64>()
                        .is_ok_and(|factor| factor == 2.0)
                    {
                        push_flag(&mut indexer_flags, FLAG_DOUBLE_UPLOAD);
                    }
                }
                "minimumratio" => minimum_ratio = parse_minimum_ratio(value),
                "minimumseedtime" => minimum_seed_time_seconds = parse_seed_time_seconds(value),
                "imdb" | "imdbid" => imdb_id = imdb_ids(value).map(|(full, _)| full),
                "tmdbid" => tmdb_id = parse_digits_i32(value),
                "poster" => poster = resolve_link(search_url, value),
                _ => {}
            }
        }
        if description.starts_with("Internal") {
            push_flag(&mut indexer_flags, FLAG_INTERNAL);
        }
        let title = title.trim().to_owned();
        if title.is_empty() {
            return None;
        }
        if magnet_url.is_none()
            && info_hash.is_some()
            && self.definition.indexer_type == IndexerType::Public
            && let Some(hash) = info_hash.as_deref()
        {
            magnet_url = Some(format!(
                "magnet:?xt=urn:btih:{hash}&dn={}",
                url_encode(&title)
            ));
        }
        if info_hash.is_none()
            && let Some(magnet) = magnet_url.as_deref()
        {
            info_hash = magnet_hash(magnet);
        }
        if download_url.is_none() && magnet_url.is_none() {
            return None;
        }
        let guid = download_url
            .clone()
            .or_else(|| magnet_url.clone())
            .unwrap_or_else(|| title.clone());
        let peers = match (seeders, leechers) {
            (Some(seeders), Some(leechers)) => Some(seeders.saturating_add(leechers)),
            (Some(seeders), None) => Some(seeders),
            (None, Some(leechers)) => Some(leechers),
            (None, None) => None,
        };
        Some(IndexerRelease {
            protocol: Protocol::Torrent,
            title,
            guid,
            size,
            download_url,
            magnet_url,
            info_hash,
            seeders,
            peers,
            published,
            usenet_date: None,
            categories,
            grabs,
            imdb_id,
            tmdb_id,
            files,
            poster,
            group: None,
            password_protected: None,
            indexer_flags,
            minimum_ratio,
            minimum_seed_time_seconds,
        })
    }

    async fn search_internal(
        &self,
        kind: SearchKind<'_>,
        page: PageRequest,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        if page.limit == Some(0) {
            return Ok(FeedPage {
                releases: Vec::new(),
                item_count: 0,
            });
        }
        if self.definition.login.is_some() {
            return Err(IndexerError::Unsupported(format!(
                "{}: definitions with a login are not supported yet",
                self.name
            )));
        }
        let (context, match_query) = self.query_context(&kind, page)?;
        let query_categories: Vec<u32> = kind
            .categories()
            .iter()
            .filter_map(|id| u32::try_from(*id).ok())
            .collect();
        let mut mapped = self.category_map.map_caps_to_trackers(&query_categories);
        if mapped.is_empty() {
            mapped = self.category_map.default_tracker_categories().to_vec();
        }
        let mut operation = Operation::default();
        let mut releases = Vec::new();
        let mut seen = HashSet::new();
        let mut sent_get_urls = HashSet::new();
        let mut item_count = 0_u32;
        let mut selected_paths = 0_usize;
        for path in &self.definition.search.paths {
            let Some(selected_categories) = select_path_categories(path, &mapped) else {
                continue;
            };
            selected_paths += 1;
            let mut path_context = context.clone();
            path_context.categories = selected_categories;
            let prepared = self.build_request(path, &path_context)?;
            if prepared.method == Method::GET
                && !sent_get_urls.insert(prepared.url.as_str().to_owned())
            {
                continue;
            }
            let fetched = self
                .fetch_url(&prepared, path.follow_redirect, false, &mut operation)
                .await?;
            let Fetched::Http(answer) = fetched else {
                continue;
            };
            let format = PageFormat::from_response(path.response.as_ref());
            let mut reader =
                ResponseReader::new(&self.definition, &path_context).with_now(self.now);
            if let Some(query) = &match_query {
                reader = reader.with_query(query.clone());
            }
            let status = answer.status;
            let body_secret = prepared.body.as_deref();
            if status.as_u16() == 429 {
                return Err(IndexerError::RateLimited {
                    retry_after: answer.retry_after,
                });
            }
            if matches!(status.as_u16(), 401 | 403) {
                let message = reader
                    .find_error(&self.definition.search.error, format, &answer.body)
                    .ok()
                    .flatten();
                if let Some(message) = message {
                    let message = scrub_text(
                        message.trim(),
                        &self.all_secrets(&prepared),
                        &answer.url,
                        body_secret,
                    );
                    return Err(IndexerError::Definition(message));
                }
                return Err(IndexerError::ApiKey);
            }
            if status.is_redirection() {
                return Err(IndexerError::HttpStatus {
                    status: status.as_u16(),
                    description: "the indexer redirected the search request".to_owned(),
                    retry_after: answer.retry_after,
                });
            }
            if status.is_success() {
                let message = reader
                    .find_error(&self.definition.search.error, format, &answer.body)
                    .map_err(|error| self.response_error(&error, &prepared, &answer.url))?;
                if let Some(message) = message {
                    let message = scrub_text(
                        message.trim(),
                        &self.all_secrets(&prepared),
                        &answer.url,
                        body_secret,
                    );
                    return Err(IndexerError::Definition(message));
                }
                let read = reader
                    .read_search_path(path, &answer.body)
                    .map_err(|error| self.response_error(&error, &prepared, &answer.url))?;
                item_count = item_count.saturating_add(raw_item_count(&read));
                for row in &read.rows {
                    if let Some(release) = self.row_to_release(row, &answer.url)
                        && seen.insert(release.guid.clone())
                    {
                        releases.push(release);
                    }
                }
            } else {
                let error_message = reader
                    .find_error(&self.definition.search.error, format, &answer.body)
                    .ok()
                    .flatten();
                let secrets = self.all_secrets(&prepared);
                let description = match &error_message {
                    Some(message) => scrub_text(message.trim(), &secrets, &answer.url, body_secret),
                    None => {
                        let text = String::from_utf8_lossy(&answer.body);
                        scrub_text(&snippet(&text), &secrets, &answer.url, body_secret)
                    }
                };
                if status.is_server_error() {
                    return Err(IndexerError::HttpStatus {
                        status: status.as_u16(),
                        description,
                        retry_after: answer.retry_after,
                    });
                }
                if error_message.is_some() {
                    return Err(IndexerError::Definition(description));
                }
                return Err(IndexerError::HttpStatus {
                    status: status.as_u16(),
                    description,
                    retry_after: answer.retry_after,
                });
            }
        }
        if selected_paths == 0 {
            return Err(IndexerError::Unsupported(format!(
                "{}: the definition has no search path for these categories",
                self.name
            )));
        }
        Ok(FeedPage {
            releases,
            item_count,
        })
    }
}

#[async_trait]
impl Indexer for DefinitionIndexer {
    fn protocol(&self) -> Protocol {
        Protocol::Torrent
    }

    async fn caps(&self) -> Result<IndexerCaps, IndexerError> {
        Ok(build_caps(&self.definition))
    }

    async fn search_movie(
        &self,
        _caps: &IndexerCaps,
        query: &MovieQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.search_internal(SearchKind::Movie(query), PageRequest::default())
            .await
            .map(|page| page.releases)
    }

    async fn search_tv(
        &self,
        _caps: &IndexerCaps,
        query: &TvQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.search_internal(SearchKind::Tv(query), PageRequest::default())
            .await
            .map(|page| page.releases)
    }

    async fn search_text(
        &self,
        _caps: &IndexerCaps,
        query: &str,
        category_ids: &[i32],
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.search_text_page(_caps, query, category_ids, PageRequest::default())
            .await
    }

    async fn search_movie_page(
        &self,
        _caps: &IndexerCaps,
        query: &MovieQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.search_internal(SearchKind::Movie(query), page)
            .await
            .map(|page| page.releases)
    }

    async fn search_tv_page(
        &self,
        _caps: &IndexerCaps,
        query: &TvQuery,
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.search_internal(SearchKind::Tv(query), page)
            .await
            .map(|page| page.releases)
    }

    async fn search_text_page(
        &self,
        _caps: &IndexerCaps,
        query: &str,
        category_ids: &[i32],
        page: PageRequest,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        self.search_internal(
            SearchKind::Text {
                query,
                categories: category_ids,
            },
            page,
        )
        .await
        .map(|page| page.releases)
    }

    async fn latest(
        &self,
        caps: &IndexerCaps,
        category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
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

    async fn latest_page(
        &self,
        _caps: &IndexerCaps,
        category_ids: &[i32],
        page: PageRequest,
        mode: FeedMode,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        self.search_internal(
            SearchKind::Feed {
                categories: category_ids,
                mode,
            },
            page,
        )
        .await
    }

    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        match self.download_release(release).await? {
            DownloadedRelease::File(bytes) => Ok(bytes),
            DownloadedRelease::Magnet(_) => Err(IndexerError::Unsupported(
                "the indexer redirected the download to a magnet link".to_owned(),
            )),
        }
    }

    async fn download_release(
        &self,
        release: &IndexerRelease,
    ) -> Result<DownloadedRelease, IndexerError> {
        if self.definition.login.is_some() {
            return Err(IndexerError::Unsupported(format!(
                "{}: definitions with a login are not supported yet",
                self.name
            )));
        }
        let download_url = release.download_url.as_deref().ok_or_else(|| {
            IndexerError::Unsupported("the release has no downloadable file".to_owned())
        })?;
        let url = Url::parse(download_url).map_err(|_| IndexerError::Url(UrlError::Invalid))?;
        self.check_allowed(&url)?;
        let mut operation = Operation::default();
        let Some(download) = &self.definition.download else {
            let (headers, secrets) =
                self.build_headers(&self.definition.search.headers, &self.context)?;
            return self
                .fetch_release_target(url, Method::GET, &headers, &secrets, &mut operation)
                .await;
        };
        let context = self.download_context(&url);
        let (headers, secrets) = self.build_download_headers(&context)?;
        let request = DownloadRequest {
            url: &url,
            context: &context,
            headers: &headers,
            secrets: &secrets,
        };
        let mut before_answer = None;
        if let Some(before) = &download.before {
            before_answer = Some(self.run_before(before, &request, &mut operation).await?);
        }
        if let Some(infohash) = &download.infohash {
            return self
                .resolve_infohash(infohash, before_answer.as_ref(), &request, &mut operation)
                .await;
        }
        if !download.selectors.is_empty() {
            return self
                .resolve_selectors(download, &request, &mut operation)
                .await;
        }
        let method = parse_request_method(download.method.as_deref(), &self.name)?;
        self.fetch_release_target(url, method, &headers, &secrets, &mut operation)
            .await
    }

    async fn test(&self) -> Result<IndexerCaps, IndexerError> {
        let caps = self.caps().await?;
        self.search_internal(
            SearchKind::Feed {
                categories: &[],
                mode: FeedMode::Search,
            },
            PageRequest {
                limit: Some(1),
                offset: 0,
            },
        )
        .await?;
        Ok(caps)
    }
}
