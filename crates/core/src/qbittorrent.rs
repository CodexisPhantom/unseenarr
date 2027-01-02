//! The qBittorrent WebUI API v2 client (docs/08-integrations.md): the
//! session, the version call that the test button uses, and the torrent
//! calls (add, add on existing files, list, properties, delete).
//!
//! The torrent calls follow Radarr's category convention. Each call names the
//! category of the download client, and a torrent in another category (or in
//! none) is never listed and never touched, even when its info hash is given.
//! Normal adds leave the save path to qBittorrent: Unseenarr reads
//! `content_path` from the torrent. Adding a torrent on top of files that
//! already exist sets the save path, category, tags, content layout and
//! `autoTMM=false`, refuses a hash already in the category, reads the major
//! version from `app/version` on every call, adds the torrent stopped and
//! rechecks it. Only a complete torrent in `pausedUP` or `stoppedUP` can be
//! started.
//!
//! Two ways to authenticate. With a username and a password the client logs
//! in and keeps the session cookie (`SID` before 5.2, `QBT_SID_<port>` in
//! 5.2 and later). qBittorrent answers a login with HTTP 200 and the body
//! `Ok.` or `Fails.`, so the status code alone does not tell a wrong password
//! from a good one. With an API key (qBittorrent 5.2 or later) every request
//! carries `Authorization: Bearer <key>` and there is no login: a key cannot
//! call the auth endpoints.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::time::Duration;

use reqwest::header::{
    AUTHORIZATION, CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue, REFERER, SET_COOKIE,
};
use reqwest::multipart::{Form, Part};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

use crate::http::{OutboundClient, UrlError, check_forwarded_url};
use crate::root_folder::folders_nested;

#[derive(Debug, PartialEq, Eq)]
pub enum QbError {
    /// The URL failed the outbound check.
    Url(UrlError),
    /// qBittorrent answered, and refused the username or password.
    Credentials,
    /// qBittorrent answered, and refused the API key.
    ApiKey,
    /// qBittorrent banned this address after failed logins (HTTP 403).
    Banned,
    /// qBittorrent answered the add call with `Fails.`.
    Rejected,
    /// qBittorrent refused the release itself. Another release can still use
    /// this client.
    Release(String),
    /// No answer, or an answer that is not from the WebUI API.
    Unavailable(String),
}

impl fmt::Display for QbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(f, "{error}"),
            Self::Credentials => f.write_str("qBittorrent refused the username or password"),
            Self::ApiKey => f.write_str("qBittorrent refused the API key"),
            Self::Banned => f.write_str("qBittorrent banned this address after failed logins"),
            Self::Rejected => f.write_str("qBittorrent refused the torrent"),
            Self::Release(reason) => write!(f, "qBittorrent refused the release: {reason}"),
            Self::Unavailable(reason) => write!(f, "qBittorrent is not available: {reason}"),
        }
    }
}

impl std::error::Error for QbError {}

impl From<UrlError> for QbError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

/// How the client proves who it is.
pub enum QbAuth {
    /// Log in with these and use the session cookie. Both may be empty when
    /// qBittorrent bypasses authentication for the address of this server.
    Password { username: String, password: String },
    /// An API key of qBittorrent 5.2 or later (`qbt_...`).
    ApiKey(String),
}

/// How qBittorrent lays out the files of an added torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentLayout {
    /// Keep the layout of the torrent.
    Original,
    /// Put every file in a folder named after the torrent.
    Subfolder,
    /// Put every file directly in the save path.
    NoSubfolder,
}

impl ContentLayout {
    /// The value of the `contentLayout` add parameter.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Subfolder => "Subfolder",
            Self::NoSubfolder => "NoSubfolder",
        }
    }
}

/// Where and how a torrent is added on top of files that already exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExistingTorrent<'a> {
    /// The folder that already holds the files, as qBittorrent sees it. Must
    /// not be empty.
    pub save_path: &'a str,
    /// The category of the download client.
    pub category: &'a str,
    /// Tags to set on the torrent. qBittorrent receives them comma
    /// separated.
    pub tags: &'a [String],
    /// How qBittorrent arranges the files.
    pub content_layout: ContentLayout,
    /// Start the torrent when the recheck leaves it complete in `pausedUP`
    /// or `stoppedUP`. Any other result stays stopped whatever this says.
    pub start: bool,
}

/// The result of the recheck after a torrent was added on top of existing
/// files.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RecheckResult {
    /// The recheck left the torrent complete in `pausedUP` or `stoppedUP`.
    /// `started` is true when the caller asked to start the torrent and the
    /// start call was made.
    Complete { started: bool },
    /// The recheck did not leave a complete paused or stopped upload, for
    /// example because files are missing or the state is `error`. A NaN
    /// progress is reported as 0.0. The torrent stays stopped and is never
    /// started.
    Incomplete { progress: f64 },
}

/// How long the client lists the category while it waits for an added torrent
/// or its recheck, how long it waits for a checking state before treating the
/// torrent as tiny enough to have finished already, and how many transient
/// listing errors it tolerates in a row.
#[derive(Debug, Clone, Copy)]
struct RecheckPoll {
    deadline: Duration,
    delay: Duration,
    grace: Duration,
    max_errors: usize,
}

impl Default for RecheckPoll {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(600),
            delay: Duration::from_secs(1),
            grace: Duration::from_secs(5),
            max_errors: 3,
        }
    }
}

pub struct QbClient {
    http: OutboundClient,
    base_url: String,
    auth: QbAuth,
    /// The session cookie of the last login (`SID=...` or `QBT_SID_<port>=...`,
    /// empty when qBittorrent let this address in without one). Shared by
    /// every call, so a poll and an add do not each log in.
    session: Mutex<Option<String>>,
}

/// A torrent of the category, as `torrents/info` lists it. A field the client
/// does not send keeps its default.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct Torrent {
    /// The info hash, lower case. The identity of the torrent.
    pub hash: String,
    pub name: String,
    pub category: String,
    /// `downloading`, `stalledUP`, `pausedDL`, `error`... as qBittorrent names it.
    pub state: String,
    /// 0 to 1.
    pub progress: f64,
    pub size: i64,
    pub amount_left: i64,
    /// Bytes per second.
    pub dlspeed: i64,
    /// Seconds; 8640000 means unknown.
    pub eta: i64,
    pub ratio: f64,
    /// Seconds.
    pub seeding_time: i64,
    /// Per-torrent ratio limit: -1 means none, -2 means use the global max_ratio.
    pub ratio_limit: Option<f64>,
    /// Per-torrent seeding time limit in minutes: -1 none, -2 use global.
    pub seeding_time_limit: Option<i64>,
    /// Global ratio limit reported by the app/preferences call.
    pub max_ratio: Option<f64>,
    /// Global seeding time limit in minutes.
    pub max_seeding_time: Option<i64>,
    /// Unix time; -1 when not completed.
    pub completion_on: i64,
    pub added_on: i64,
    pub save_path: String,
    /// The file or folder of the torrent. Unseenarr imports from here, as the
    /// client reports it.
    pub content_path: String,
}

/// The `torrents/properties` answer, the fields Unseenarr reads.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct TorrentProperties {
    pub save_path: String,
    /// Unix time; -1 when not completed.
    pub completion_date: i64,
    pub addition_date: i64,
    pub total_size: i64,
    pub total_downloaded: i64,
    pub share_ratio: f64,
    /// Seconds.
    pub seeding_time: i64,
}

/// Per-torrent share limits sent when a torrent is added (issue #725). A
/// `None` field tells qBittorrent to use its global rule for that limit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShareLimits {
    /// Stop seeding at this ratio.
    pub ratio_limit: Option<f64>,
    /// Stop seeding after this many minutes.
    pub seeding_time_minutes: Option<i64>,
}

impl ShareLimits {
    /// True when at least one limit is set; otherwise the client's global rule
    /// needs no per-torrent call.
    #[must_use]
    pub const fn is_set(&self) -> bool {
        self.ratio_limit.is_some() || self.seeding_time_minutes.is_some()
    }
}

impl Torrent {
    /// True when the client reports the torrent complete and actively
    /// uploading: uploading, stalled or forced.
    pub fn is_seeding(&self) -> bool {
        self.is_complete() && matches!(self.state.as_str(), "uploading" | "stalledUP" | "forcedUP")
    }

    /// True when the torrent is complete and its reported seeding time counts
    /// toward an obligation: actively seeding, queued to seed, or paused or
    /// stopped. A torrent paused or stopped by its seeding limit still
    /// qualifies once `seeding_time` meets the minimum.
    pub fn is_complete_for_seeding(&self) -> bool {
        self.is_complete()
            && matches!(
                self.state.as_str(),
                "uploading" | "stalledUP" | "forcedUP" | "queuedUP" | "pausedUP" | "stoppedUP"
            )
    }

    fn is_complete(&self) -> bool {
        self.progress.is_finite() && self.progress >= 1.0
    }

    /// True while qBittorrent is checking the files of the torrent.
    pub fn is_checking(&self) -> bool {
        matches!(
            self.state.as_str(),
            "checkingUP" | "checkingDL" | "checkingResumeData"
        )
    }

    /// True when the download is done and a seeding limit is reached. A limit
    /// of -1 or missing means no limit, which never finishes on its own; -2
    /// on a per-torrent field means the global max_* value.
    pub fn seeding_finished(&self) -> bool {
        if !self.progress.is_finite() || self.progress < 1.0 {
            return false;
        }
        if !matches!(self.state.as_str(), "pausedUP" | "stoppedUP") {
            return false;
        }
        let ratio_limit = match self.ratio_limit {
            Some(limit) if (limit - -2.0).abs() < f64::EPSILON => self.max_ratio,
            other => other,
        };
        let ratio_done = match ratio_limit {
            Some(limit) if limit >= 0.0 => self.ratio >= limit,
            _ => false,
        };
        if ratio_done {
            return true;
        }
        let time_limit = match self.seeding_time_limit {
            Some(-2) => self.max_seeding_time,
            other => other,
        };
        match time_limit {
            Some(limit) if limit >= 0 => self.seeding_time >= limit.saturating_mul(60),
            _ => false,
        }
    }
}

// No derive: the password and the key must not reach a log line.
impl fmt::Debug for QbClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QbClient")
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

/// The step of the test, so an error says where it happened. The body is the
/// first words of a text answer, which tells a qBittorrent message from a
/// proxy page.
async fn unexpected(step: &str, response: reqwest::Response) -> QbError {
    unexpected_answer(step, response, false).await
}

async fn unexpected_answer(step: &str, response: reqwest::Response, release: bool) -> QbError {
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
        QbError::Release(reason)
    } else {
        QbError::Unavailable(reason)
    }
}

fn unavailable(error: reqwest::Error) -> QbError {
    // `without_url`: the reason must not echo the address with credentials.
    QbError::Unavailable(error.without_url().to_string())
}

/// The `name=value` pair of a session cookie from one `Set-Cookie` header.
/// The name is `SID` or starts with `QBT_SID_`, and a clearing cookie with an
/// empty value is skipped.
fn session_cookie(header: &str) -> Option<String> {
    let pair = header.split(';').next()?.trim();
    let (name, value) = pair.split_once('=')?;
    if value.trim().is_empty() {
        return None;
    }
    let name = name.trim();
    (name == "SID" || name.starts_with("QBT_SID_")).then(|| pair.to_owned())
}

impl QbClient {
    /// `base_url` is the WebUI address, for example `http://qbittorrent:8080`.
    pub fn new(http: OutboundClient, base_url: &str, auth: QbAuth) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            auth,
            session: Mutex::new(None),
        }
    }

    /// Logs in and returns the session cookie (`SID=...` or
    /// `QBT_SID_<port>=...`, under the name qBittorrent gave it).
    async fn login(&self, username: &str, password: &str) -> Result<String, QbError> {
        let response = self
            .http
            .request(
                Method::POST,
                &format!("{}/api/v2/auth/login", self.base_url),
            )?
            // qBittorrent rejects a request whose Referer is not its own host.
            .header(REFERER, &self.base_url)
            .form(&[("username", username), ("password", password)])
            .send()
            .await
            .map_err(unavailable)?;
        let status = response.status();
        match status {
            // Older versions answer 200 with a body; newer ones may answer
            // 204 without one.
            StatusCode::OK | StatusCode::NO_CONTENT => {}
            StatusCode::UNAUTHORIZED => return Err(QbError::Credentials),
            StatusCode::FORBIDDEN => return Err(QbError::Banned),
            _ => return Err(unexpected("the login", response).await),
        }
        let cookie = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(session_cookie);
        if status == StatusCode::NO_CONTENT {
            return Ok(cookie.unwrap_or_default());
        }
        let body = response.text().await.map_err(unavailable)?;
        match (body.trim(), cookie) {
            ("Fails.", _) => Err(QbError::Credentials),
            // With "bypass authentication for localhost" there is no cookie.
            ("Ok.", cookie) => Ok(cookie.unwrap_or_default()),
            _ => Err(QbError::Unavailable(
                "the address does not answer like the qBittorrent WebUI".to_owned(),
            )),
        }
    }

    /// The qBittorrent version, for example `v4.6.2`.
    async fn version_text(&self) -> Result<String, QbError> {
        let response = self
            .call(
                "the version call",
                Method::GET,
                "/api/v2/app/version",
                |r| r,
            )
            .await?;
        Ok(response
            .text()
            .await
            .map_err(unavailable)?
            .trim()
            .to_owned())
    }

    /// Authenticates and returns the qBittorrent version, for example
    /// `v4.6.2`.
    pub async fn test(&self) -> Result<String, QbError> {
        self.version_text().await
    }

    /// The major version of qBittorrent, read from `app/version` on every
    /// call. The parameter names of the add and start calls differ between
    /// version 4 and version 5, and a client can be upgraded between calls.
    async fn major_version(&self) -> Result<u32, QbError> {
        let version = self.version_text().await?;
        parse_major_version(&version).ok_or_else(|| {
            QbError::Unavailable(format!(
                "the version call answered with an unknown version: {version}"
            ))
        })
    }

    /// The session cookie to use. `stale` is the cookie that qBittorrent just
    /// refused: when the stored one is another, a concurrent call has already
    /// logged in again and its cookie is used.
    async fn cookie(
        &self,
        username: &str,
        password: &str,
        stale: Option<&str>,
    ) -> Result<String, QbError> {
        let mut session = self.session.lock().await;
        if let Some(cookie) = session.as_deref()
            && Some(cookie) != stale
        {
            return Ok(cookie.to_owned());
        }
        let cookie = self.login(username, password).await?;
        *session = Some(cookie.clone());
        Ok(cookie)
    }

    /// Sends one request with the credentials and returns the answer when it
    /// is a success. `build` adds the query or the form. An expired session
    /// (qBittorrent answers 403) logs in again once and repeats the request,
    /// so the caller does not see it.
    async fn call(
        &self,
        step: &str,
        method: Method,
        path: &str,
        build: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response, QbError> {
        self.call_with(step, method, path, build, false).await
    }

    /// `call`, with `release_refusals` set for calls that add one release:
    /// a refusal status is about the release, not the client.
    async fn call_with(
        &self,
        step: &str,
        method: Method,
        path: &str,
        build: impl Fn(RequestBuilder) -> RequestBuilder,
        release_refusals: bool,
    ) -> Result<Response, QbError> {
        let url = format!("{}{path}", self.base_url);
        let mut stale: Option<String> = None;
        loop {
            let request =
                build(self.http.request(method.clone(), &url)?).header(REFERER, &self.base_url);
            let (request, used) = match &self.auth {
                QbAuth::ApiKey(key) => {
                    (request.header(AUTHORIZATION, format!("Bearer {key}")), None)
                }
                QbAuth::Password { username, password } => {
                    let cookie = self.cookie(username, password, stale.as_deref()).await?;
                    // No cookie: qBittorrent let this address in without a login.
                    if cookie.is_empty() {
                        (request, Some(cookie))
                    } else {
                        (request.header(COOKIE, cookie.clone()), Some(cookie))
                    }
                }
            };
            let response = request.send().await.map_err(unavailable)?;
            match (response.status(), &self.auth) {
                (status, _) if status.is_success() => return Ok(response),
                (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, QbAuth::ApiKey(_)) => {
                    return Err(QbError::ApiKey);
                }
                (StatusCode::UNAUTHORIZED, QbAuth::Password { .. }) => {
                    return Err(QbError::Credentials);
                }
                (StatusCode::FORBIDDEN, QbAuth::Password { .. }) if stale.is_none() => {
                    stale = used;
                }
                (StatusCode::FORBIDDEN, QbAuth::Password { .. }) => {
                    return Err(QbError::Credentials);
                }
                _ => {
                    let release = release_refusals && refuses_release(response.status());
                    return Err(unexpected_answer(step, response, release).await);
                }
            }
        }
    }

    /// The JSON answer of a call, or the call's error.
    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        step: &str,
        path: &str,
        build: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<T, QbError> {
        let text = self
            .call(step, Method::GET, path, build)
            .await?
            .text()
            .await
            .map_err(unavailable)?;
        serde_json::from_str(&text)
            .map_err(|_| QbError::Unavailable(format!("{step} did not answer with JSON")))
    }

    /// Creates the category when the client has none of that name. The save
    /// path stays empty: the client decides where its torrents go.
    async fn ensure_category(&self, category: &str) -> Result<(), QbError> {
        let known: HashMap<String, serde_json::Value> = self
            .json("the categories call", "/api/v2/torrents/categories", |r| r)
            .await?;
        if known.contains_key(category) {
            return Ok(());
        }
        self.call(
            "the category creation",
            Method::POST,
            "/api/v2/torrents/createCategory",
            |r| r.form(&[("category", category)]),
        )
        .await?;
        Ok(())
    }

    /// Adds a magnet link or the URL of a torrent file under `category`,
    /// creating the category when it is missing. The save path is left to the
    /// client.
    ///
    /// Returns the info hash (lower case) of a magnet link. qBittorrent
    /// fetches a torrent URL itself and does not report the hash, so the
    /// answer is `None` and the caller finds the torrent by listing the
    /// category.
    pub async fn add(&self, category: &str, url: &str) -> Result<Option<String>, QbError> {
        check_category(category)?;
        let scheme = Url::parse(url).map(|url| url.scheme().to_owned());
        match scheme.as_deref() {
            Ok("magnet") => {}
            // qBittorrent fetches a torrent URL itself, so an http(s) URL
            // passes the forwarded URL check (docs/11) before it is sent on.
            Ok("http" | "https") => {
                check_forwarded_url(url)
                    .await
                    .map_err(|error| QbError::Release(error.to_string()))?;
            }
            _ => {
                return Err(QbError::Release(
                    "only a magnet link or an http(s) torrent URL can be added".to_owned(),
                ));
            }
        }
        self.ensure_category(category).await?;
        let response = self
            .call_with(
                "the add call",
                Method::POST,
                "/api/v2/torrents/add",
                |r| r.form(&[("urls", url), ("category", category)]),
                true,
            )
            .await?;
        // qBittorrent answers 200 with `Ok.` or `Fails.`.
        if response.text().await.map_err(unavailable)?.trim() == "Fails." {
            return Err(QbError::Rejected);
        }
        Ok(magnet_hash(url))
    }

    /// Uploads a `.torrent` file under `category`, creating the category when
    /// it is missing. qBittorrent reports no hash for an uploaded file, so the
    /// caller passes the hash it read from the file.
    pub async fn add_file(
        &self,
        category: &str,
        filename: &str,
        torrent: &[u8],
    ) -> Result<(), QbError> {
        check_category(category)?;
        self.ensure_category(category).await?;
        let response = self
            .call_with(
                "the add call",
                Method::POST,
                "/api/v2/torrents/add",
                |r| {
                    r.multipart(
                        torrent_form(filename, torrent).text("category", category.to_owned()),
                    )
                },
                true,
            )
            .await?;
        // qBittorrent answers 200 with `Ok.` or `Fails.`; older versions send
        // an empty body on success.
        if response.text().await.map_err(unavailable)?.trim() == "Fails." {
            return Err(QbError::Rejected);
        }
        Ok(())
    }

    /// Sets the per-torrent share limits of `hashes` (issue #725). A limit
    /// left `None` is sent as -2, which tells qBittorrent to use its global
    /// setting for that limit.
    pub async fn set_share_limits(
        &self,
        hashes: &[String],
        limits: ShareLimits,
    ) -> Result<(), QbError> {
        let joined = hashes.join("|");
        let ratio = limits.ratio_limit.unwrap_or(-2.0).to_string();
        let time = limits.seeding_time_minutes.unwrap_or(-2).to_string();
        self.call(
            "the share limit call",
            Method::POST,
            "/api/v2/torrents/setShareLimits",
            |r| {
                r.form(&[
                    ("hashes", joined.as_str()),
                    ("ratioLimit", ratio.as_str()),
                    ("seedingTimeLimit", time.as_str()),
                    ("inactiveSeedingTimeLimit", "-2"),
                ])
            },
        )
        .await?;
        Ok(())
    }

    /// Uploads a `.torrent` file stopped on top of files that already exist
    /// and rechecks it. `info_hash` is the hash read from the file and must be
    /// 40 hex characters. The category is listed before the upload and a
    /// torrent already in it is refused, because qBittorrent answers `Ok.` to
    /// a duplicate add and would leave the existing torrent to be rechecked
    /// and possibly started. The torrent is added under the category with
    /// `save_path`, `tags`, `content_layout`, `autoTMM=false` and the stopped
    /// parameter of the client's version: `paused` on qBittorrent 4 and
    /// `stopped` on qBittorrent 5. The version is read on every call.
    ///
    /// The client then calls `torrents/recheck` for the hash the category
    /// listing returns and waits for the checking state to appear, then for
    /// it to end. A tiny torrent can finish before the first listing sees
    /// checking; after a short grace period the poll accepts a non-checking
    /// state. The whole wait uses a deadline of ten minutes and retries a
    /// bounded number of transient listing errors.
    ///
    /// A torrent is complete only when progress is a finite value of at least
    /// 1.0 and the state is `pausedUP` or `stoppedUP`. Every other state,
    /// including `error`, `missingFiles`, `moving` and `allocating`, stays
    /// stopped and returns `Incomplete`. A complete torrent is started only
    /// when `existing.start` is set, with `torrents/resume` on qBittorrent 4
    /// and `torrents/start` on qBittorrent 5. No call starts a torrent that
    /// is not complete, so this flow never downloads data.
    pub async fn add_existing(
        &self,
        filename: &str,
        torrent: &[u8],
        info_hash: &str,
        existing: &ExistingTorrent<'_>,
    ) -> Result<RecheckResult, QbError> {
        self.add_existing_with(
            filename,
            torrent,
            info_hash,
            existing,
            RecheckPoll::default(),
        )
        .await
    }

    /// Uploads a `.torrent` file stopped on top of existing files and waits
    /// until the category lists it, without rechecking or starting it. The
    /// caller can release any client lock before calling
    /// [`Self::settle_existing`], which rechecks and starts only a complete
    /// torrent. Returns the hash from the category listing.
    ///
    /// # Errors
    /// Returns an error when the category or save path is empty, the hash is
    /// malformed, the torrent is already in the category, the client is
    /// unavailable or the added torrent does not appear.
    pub async fn add_existing_stopped(
        &self,
        filename: &str,
        torrent: &[u8],
        info_hash: &str,
        existing: &ExistingTorrent<'_>,
    ) -> Result<String, QbError> {
        let (listed, _, _) = self
            .add_stopped_with(
                filename,
                torrent,
                info_hash,
                existing,
                RecheckPoll::default(),
            )
            .await?;
        Ok(listed.hash)
    }

    async fn add_existing_with(
        &self,
        filename: &str,
        torrent: &[u8],
        info_hash: &str,
        existing: &ExistingTorrent<'_>,
        poll: RecheckPoll,
    ) -> Result<RecheckResult, QbError> {
        let (listed, major, deadline) = self
            .add_stopped_with(filename, torrent, info_hash, existing, poll)
            .await?;
        self.recheck(&listed.hash).await?;
        let checked = self
            .wait_for_recheck(existing.category, &listed.hash, poll, deadline)
            .await?;
        self.result_after_recheck(major, &checked, existing.start)
            .await
    }

    async fn add_stopped_with(
        &self,
        filename: &str,
        torrent: &[u8],
        info_hash: &str,
        existing: &ExistingTorrent<'_>,
        poll: RecheckPoll,
    ) -> Result<(Torrent, u32, Instant), QbError> {
        check_category(existing.category)?;
        check_save_path(existing.save_path)?;
        let wanted = check_info_hash(info_hash)?;
        let major = self.major_version().await?;
        self.ensure_category(existing.category).await?;
        if self
            .torrents(existing.category)
            .await?
            .iter()
            .any(|torrent| torrent.hash == wanted)
        {
            return Err(QbError::Release(format!(
                "the torrent {wanted} is already in the category"
            )));
        }
        let stopped_field = if major >= 5 { "stopped" } else { "paused" };
        self.upload_stopped(filename, torrent, existing, stopped_field)
            .await?;
        let deadline = Instant::now() + poll.deadline;
        let listed = self
            .wait_for_torrent_with_deadline(
                existing.category,
                &wanted,
                poll,
                deadline,
                "the added torrent did not appear in the category",
                |_| true,
            )
            .await?;
        Ok((listed, major, deadline))
    }

    /// Rechecks a torrent that is already in the category after a restart
    /// between the stopped add and the recheck. `None` means the category no
    /// longer holds the hash. Only a complete torrent can be started, and
    /// only when `start` is set; every other state stays stopped.
    ///
    /// # Errors
    /// Returns an error when the category is empty, the hash is malformed,
    /// the client is unavailable or the recheck does not finish.
    pub async fn settle_existing(
        &self,
        category: &str,
        info_hash: &str,
        start: bool,
    ) -> Result<Option<RecheckResult>, QbError> {
        self.settle_existing_with(category, info_hash, start, RecheckPoll::default())
            .await
    }

    async fn settle_existing_with(
        &self,
        category: &str,
        info_hash: &str,
        start: bool,
        poll: RecheckPoll,
    ) -> Result<Option<RecheckResult>, QbError> {
        check_category(category)?;
        let wanted = check_info_hash(info_hash)?;
        let Some(listed) = self
            .torrents(category)
            .await?
            .into_iter()
            .find(|torrent| torrent.hash == wanted)
        else {
            return Ok(None);
        };
        let deadline = Instant::now() + poll.deadline;
        // A new recheck would restart a running one from zero. Reading resume
        // data, as right after an add, is not a check of the files.
        if !matches!(listed.state.as_str(), "checkingUP" | "checkingDL") {
            self.recheck(&wanted).await?;
        }
        let checked = self
            .wait_for_recheck(category, &wanted, poll, deadline)
            .await?;
        let major = if start && recheck_complete(&checked) {
            Some(self.major_version().await?)
        } else {
            None
        };
        let result = match major {
            Some(major) => self.result_after_recheck(major, &checked, true).await?,
            None => {
                if recheck_complete(&checked) {
                    RecheckResult::Complete { started: false }
                } else {
                    let progress = if checked.progress.is_finite() {
                        checked.progress
                    } else {
                        0.0
                    };
                    RecheckResult::Incomplete { progress }
                }
            }
        };
        Ok(Some(result))
    }

    async fn result_after_recheck(
        &self,
        major: u32,
        checked: &Torrent,
        start: bool,
    ) -> Result<RecheckResult, QbError> {
        if !recheck_complete(checked) {
            let progress = if checked.progress.is_finite() {
                checked.progress
            } else {
                0.0
            };
            return Ok(RecheckResult::Incomplete { progress });
        }
        if start {
            self.start(major, &checked.hash).await?;
            return Ok(RecheckResult::Complete { started: true });
        }
        Ok(RecheckResult::Complete { started: false })
    }

    async fn upload_stopped(
        &self,
        filename: &str,
        torrent: &[u8],
        existing: &ExistingTorrent<'_>,
        stopped_field: &'static str,
    ) -> Result<(), QbError> {
        let response = self
            .call_with(
                "the add call",
                Method::POST,
                "/api/v2/torrents/add",
                |r| {
                    r.multipart(
                        torrent_form(filename, torrent)
                            .text("category", existing.category.to_owned())
                            .text("savepath", existing.save_path.to_owned())
                            .text("tags", existing.tags.join(","))
                            .text("contentLayout", existing.content_layout.as_str().to_owned())
                            .text("autoTMM", "false".to_owned())
                            .text(stopped_field, "true".to_owned()),
                    )
                },
                true,
            )
            .await?;
        if response.text().await.map_err(unavailable)?.trim() == "Fails." {
            return Err(QbError::Rejected);
        }
        Ok(())
    }

    async fn recheck(&self, hash: &str) -> Result<(), QbError> {
        self.call(
            "the recheck call",
            Method::POST,
            "/api/v2/torrents/recheck",
            |r| r.form(&[("hashes", hash)]),
        )
        .await?;
        Ok(())
    }

    async fn start(&self, major: u32, hash: &str) -> Result<(), QbError> {
        let path = if major >= 5 {
            "/api/v2/torrents/start"
        } else {
            "/api/v2/torrents/resume"
        };
        self.call("the start call", Method::POST, path, |r| {
            r.form(&[("hashes", hash)])
        })
        .await?;
        Ok(())
    }

    /// Lists `category` until the torrent with `hash` is listed and `ready`
    /// accepts it. `hash` is lower case, as qBittorrent reports it. Returns
    /// `waiting_for` as an unavailable error when the deadline passes.
    async fn wait_for_torrent_with_deadline(
        &self,
        category: &str,
        hash: &str,
        poll: RecheckPoll,
        deadline: Instant,
        waiting_for: &str,
        ready: impl Fn(&Torrent) -> bool,
    ) -> Result<Torrent, QbError> {
        let mut errors = 0;
        loop {
            if let Some(torrent) = self
                .next_torrent(category, hash, poll, deadline, &mut errors)
                .await?
                && ready(&torrent)
            {
                return Ok(torrent);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(QbError::Unavailable(waiting_for.to_owned()));
            }
            let wait = poll.delay.min(deadline - now);
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
    }

    async fn wait_for_recheck(
        &self,
        category: &str,
        hash: &str,
        poll: RecheckPoll,
        deadline: Instant,
    ) -> Result<Torrent, QbError> {
        let grace_deadline = (Instant::now() + poll.grace).min(deadline);
        let mut errors = 0;
        loop {
            if let Some(torrent) = self
                .next_torrent(category, hash, poll, deadline, &mut errors)
                .await?
            {
                if matches!(torrent.state.as_str(), "checkingUP" | "checkingDL") {
                    return self
                        .wait_for_torrent_with_deadline(
                            category,
                            hash,
                            poll,
                            deadline,
                            "the recheck did not finish",
                            recheck_settled,
                        )
                        .await;
                }
                if recheck_complete(&torrent) {
                    return Ok(torrent);
                }
            }
            let now = Instant::now();
            if now >= grace_deadline {
                break;
            }
            let wait = poll.delay.min(grace_deadline - now);
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        self.wait_for_torrent_with_deadline(
            category,
            hash,
            poll,
            deadline,
            "the recheck did not finish",
            recheck_settled,
        )
        .await
    }

    async fn next_torrent(
        &self,
        category: &str,
        hash: &str,
        poll: RecheckPoll,
        deadline: Instant,
        errors: &mut usize,
    ) -> Result<Option<Torrent>, QbError> {
        loop {
            match self.torrents(category).await {
                Ok(listed) => {
                    *errors = 0;
                    return Ok(listed.into_iter().find(|torrent| torrent.hash == hash));
                }
                Err(error @ QbError::Unavailable(_)) => {
                    *errors += 1;
                    if *errors > poll.max_errors {
                        return Err(error);
                    }
                }
                Err(error) => return Err(error),
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let wait = poll.delay.min(deadline - now);
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
    }

    /// Every torrent of the client, in every category. Used only to check
    /// whether a torrent outside our category shares files with one we are
    /// about to delete. The delete calls themselves still take only hashes
    /// from [`Self::torrents`] of our category.
    pub async fn all_torrents(&self) -> Result<Vec<Torrent>, QbError> {
        let mut torrents: Vec<Torrent> = self
            .json("the torrent list", "/api/v2/torrents/info", |r| r)
            .await?;
        for torrent in &mut torrents {
            torrent.hash.make_ascii_lowercase();
        }
        Ok(torrents)
    }

    /// The torrents of `category`, and no others.
    pub async fn torrents(&self, category: &str) -> Result<Vec<Torrent>, QbError> {
        check_category(category)?;
        let mut torrents: Vec<Torrent> = self
            .json("the torrent list", "/api/v2/torrents/info", |r| {
                r.query(&[("category", category)])
            })
            .await?;
        // The filter is the client's; the check is ours, so that a client
        // that ignores it still leaks nothing.
        torrents.retain(|torrent| torrent.category == category);
        for torrent in &mut torrents {
            torrent.hash.make_ascii_lowercase();
        }
        Ok(torrents)
    }

    /// The properties of one torrent of `category`; `None` when the hash is
    /// not in that category.
    pub async fn properties(
        &self,
        category: &str,
        hash: &str,
    ) -> Result<Option<TorrentProperties>, QbError> {
        let hash = hash.to_ascii_lowercase();
        if !self
            .torrents(category)
            .await?
            .iter()
            .any(|t| t.hash == hash)
        {
            return Ok(None);
        }
        match self
            .json("the properties call", "/api/v2/torrents/properties", |r| {
                r.query(&[("hash", hash.as_str())])
            })
            .await
        {
            Ok(properties) => Ok(Some(properties)),
            // Removed between the list and this call.
            Err(QbError::Unavailable(reason)) if reason.contains("HTTP 404") => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Deletes the torrents of `category` among `hashes`, with their files
    /// when `delete_files` is set. A hash that is not in the category is
    /// skipped. Returns the hashes that were deleted.
    pub async fn delete(
        &self,
        category: &str,
        hashes: &[String],
        delete_files: bool,
        keep: impl Fn(&Torrent) -> bool,
    ) -> Result<Vec<String>, QbError> {
        let wanted: HashSet<String> = hashes.iter().map(|h| h.to_ascii_lowercase()).collect();
        // The hashes sent are the client's own, never the caller's text, so
        // `all` or a `|` list cannot widen the delete. `keep` rechecks each
        // torrent against this fresh listing, so a torrent that resumed
        // seeding after the caller listed it is left alone.
        let ours: Vec<String> = self
            .torrents(category)
            .await?
            .into_iter()
            .filter(|torrent| keep(torrent))
            .map(|torrent| torrent.hash)
            .filter(|hash| wanted.contains(hash))
            .collect();
        if !ours.is_empty() {
            self.delete_hashes(&ours, delete_files).await?;
        }
        Ok(ours)
    }

    /// Deletes the torrents of `category` among `hashes` that `keep` selects.
    /// A torrent whose files are shared with another torrent that stays in
    /// the client has only its entry removed, so the remaining torrent keeps
    /// its data. The other torrents have their files removed as usual. One
    /// listing is taken, and the hashes sent are the client's own.
    pub async fn delete_keeping_shared_files(
        &self,
        category: &str,
        hashes: &[String],
        keep: impl Fn(&Torrent) -> bool,
    ) -> Result<Vec<String>, QbError> {
        let wanted: HashSet<String> = hashes.iter().map(|h| h.to_ascii_lowercase()).collect();
        let listed = self.torrents(category).await?;
        let targets: Vec<Torrent> = listed
            .iter()
            .filter(|torrent| keep(torrent) && wanted.contains(&torrent.hash))
            .cloned()
            .collect();
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let target_hashes: HashSet<&str> = targets
            .iter()
            .map(|torrent| torrent.hash.as_str())
            .collect();
        // A torrent in another category, including one the user added by
        // hand, can use the same files. List every torrent of the client
        // before deleting any files; a failed listing deletes nothing.
        let all = self.all_torrents().await?;
        let remaining: Vec<String> = all
            .iter()
            .filter(|torrent| !target_hashes.contains(torrent.hash.as_str()))
            .map(torrent_content_path)
            .collect();
        let mut safe = Vec::new();
        let mut keep_files = Vec::new();
        for torrent in &targets {
            let path = torrent_content_path(torrent);
            let shared = remaining.iter().any(|other| paths_overlap(&path, other));
            if shared {
                keep_files.push(torrent.hash.clone());
            } else {
                safe.push(torrent.hash.clone());
            }
        }
        if !safe.is_empty() {
            self.delete_hashes(&safe, true).await?;
        }
        if !keep_files.is_empty() {
            self.delete_hashes(&keep_files, false).await?;
        }
        Ok(targets.into_iter().map(|torrent| torrent.hash).collect())
    }

    async fn delete_hashes(&self, hashes: &[String], delete_files: bool) -> Result<(), QbError> {
        let joined = hashes.join("|");
        self.call(
            "the delete call",
            Method::POST,
            "/api/v2/torrents/delete",
            |r| {
                r.form(&[
                    ("hashes", joined.as_str()),
                    ("deleteFiles", if delete_files { "true" } else { "false" }),
                ])
            },
        )
        .await?;
        Ok(())
    }
}

/// The path qBittorrent lists for a torrent's files. An empty `content_path`
/// falls back to `save_path` joined with the torrent name so two entries of
/// one folder still compare as shared.
fn torrent_content_path(torrent: &Torrent) -> String {
    let content = torrent.content_path.trim();
    if !content.is_empty() {
        return content.to_owned();
    }
    let save = torrent.save_path.trim();
    let name = torrent.name.trim();
    if save.is_empty() {
        return name.to_owned();
    }
    if name.is_empty() {
        return save.to_owned();
    }
    let separator = if save.contains('\\') { '\\' } else { '/' };
    format!("{}{separator}{name}", save.trim_end_matches(['/', '\\']))
}

/// Whether two torrent paths touch the same files: equal, or one below the
/// other. Compared by path components through the root folder helper, which
/// also folds case, so a false overlap only keeps files.
fn paths_overlap(first: &str, second: &str) -> bool {
    !first.is_empty() && !second.is_empty() && folders_nested(first, second)
}

/// An empty category matches the torrents that have none, which are not ours.
fn check_category(category: &str) -> Result<(), QbError> {
    if category.trim().is_empty() {
        return Err(QbError::Unavailable("the category is empty".to_owned()));
    }
    Ok(())
}

/// An empty save path would let qBittorrent pick its own folder, not the
/// folder that already holds the files.
fn check_save_path(save_path: &str) -> Result<(), QbError> {
    if save_path.trim().is_empty() {
        return Err(QbError::Unavailable("the save path is empty".to_owned()));
    }
    Ok(())
}

fn check_info_hash(info_hash: &str) -> Result<String, QbError> {
    if info_hash.len() != 40 || !info_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(QbError::Unavailable(
            "the info hash is not 40 hex characters".to_owned(),
        ));
    }
    Ok(info_hash.to_ascii_lowercase())
}

fn recheck_settled(torrent: &Torrent) -> bool {
    !torrent.is_checking() && !matches!(torrent.state.as_str(), "moving" | "allocating")
}

fn recheck_complete(torrent: &Torrent) -> bool {
    torrent.progress.is_finite()
        && torrent.progress >= 1.0
        && matches!(torrent.state.as_str(), "pausedUP" | "stoppedUP")
}

fn torrent_form(filename: &str, torrent: &[u8]) -> Form {
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-bittorrent"),
    );
    let part = Part::bytes(torrent.to_vec())
        .file_name(filename.to_owned())
        .headers(headers);
    Form::new().part("torrents", part)
}

/// The major version in a qBittorrent version answer, such as `4` for
/// `v4.6.2` or `5` for `5.3.1`. A leading `v` is optional.
fn parse_major_version(version: &str) -> Option<u32> {
    let version = version.trim();
    let version = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    let end = version
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(version.len());
    version[..end].parse().ok()
}

/// The info hash of a magnet link, lower case hex. A v2 `btmh` topic is
/// preferred over `btih` whatever their order, because qBittorrent reports
/// the truncated v2 hash for hybrid torrents. The `btih` topic is 40 hex
/// digits or 32 base32 characters.
pub fn magnet_hash(link: &str) -> Option<String> {
    let link = Url::parse(link)
        .ok()
        .filter(|url| url.scheme() == "magnet")?;
    let mut btih = None;
    for (key, value) in link.query_pairs() {
        if key != "xt" {
            continue;
        }
        if let Some(topic) = prefixed(&value, "urn:btmh:") {
            if let Some(hash) = topic
                .strip_prefix("1220")
                .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                // qBittorrent reports the first 20 bytes of a v2 info hash.
                return Some(hash[..40].to_ascii_lowercase());
            }
            continue;
        }
        if btih.is_none()
            && let Some(topic) = prefixed(&value, "urn:btih:")
        {
            btih = match topic.len() {
                40 if topic.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    Some(topic.to_ascii_lowercase())
                }
                32 => base32_to_hex(topic),
                _ => None,
            };
        }
    }
    btih
}

fn prefixed<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    value
        .get(..prefix.len())
        .filter(|start| start.eq_ignore_ascii_case(prefix))
        .map(|_| &value[prefix.len()..])
}

fn base32_to_hex(text: &str) -> Option<String> {
    let (mut bits, mut count, mut hex) = (0u32, 0u32, String::new());
    for byte in text.bytes() {
        let value = match byte.to_ascii_uppercase() {
            letter @ b'A'..=b'Z' => letter - b'A',
            digit @ b'2'..=b'7' => digit - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u32::from(value);
        count += 5;
        if count >= 8 {
            count -= 8;
            write!(hex, "{:02x}", (bits >> count) & 0xff).ok()?;
            bits &= (1 << count) - 1;
        }
    }
    Some(hex)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use wiremock::matchers::{
        body_string_contains, header, method, path, query_param, query_param_is_missing,
    };
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn client(server: &MockServer, password: &str) -> QbClient {
        QbClient::new(
            OutboundClient::new().unwrap(),
            &format!("{}/", server.uri()),
            QbAuth::Password {
                username: "admin".into(),
                password: password.into(),
            },
        )
    }

    fn key_client(server: &MockServer, key: &str) -> QbClient {
        QbClient::new(
            OutboundClient::new().unwrap(),
            &server.uri(),
            QbAuth::ApiKey(key.into()),
        )
    }

    async fn login_answer(server: &MockServer, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(response)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_good_login_returns_the_version() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .and(body_string_contains("username=admin"))
            .and(body_string_contains("password=pa%26ss"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=abc123; HttpOnly; path=/")
                    .set_body_string("Ok."),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v4.6.2"))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, "pa&ss").test().await.as_deref(),
            Ok("v4.6.2")
        );
    }

    #[tokio::test]
    async fn a_200_with_fails_is_wrong_credentials() {
        let server = MockServer::start().await;
        login_answer(
            &server,
            ResponseTemplate::new(200).set_body_string("Fails."),
        )
        .await;
        assert_eq!(
            client(&server, "bad").test().await,
            Err(QbError::Credentials)
        );
    }

    #[tokio::test]
    async fn a_204_login_is_a_good_login_and_a_401_is_wrong_credentials() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(204).insert_header("set-cookie", "SID=n1; path=/"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .and(header("cookie", "SID=n1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5.1.0"))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, "good").test().await.as_deref(),
            Ok("v5.1.0")
        );

        let server = MockServer::start().await;
        login_answer(&server, ResponseTemplate::new(401)).await;
        assert_eq!(
            client(&server, "bad").test().await,
            Err(QbError::Credentials)
        );
    }

    #[tokio::test]
    async fn a_403_on_login_is_a_ban() {
        let server = MockServer::start().await;
        login_answer(&server, ResponseTemplate::new(403)).await;
        assert_eq!(client(&server, "x").test().await, Err(QbError::Banned));
    }

    #[tokio::test]
    async fn another_server_is_not_qbittorrent() {
        let server = MockServer::start().await;
        login_answer(
            &server,
            ResponseTemplate::new(200).set_body_string("<html>"),
        )
        .await;
        assert!(matches!(
            client(&server, "x").test().await,
            Err(QbError::Unavailable(_))
        ));
        let server = MockServer::start().await;
        login_answer(&server, ResponseTemplate::new(404)).await;
        assert!(matches!(
            client(&server, "x").test().await,
            Err(QbError::Unavailable(_))
        ));
    }

    #[test]
    fn a_session_cookie_is_a_trimmed_name_value_pair() {
        assert_eq!(
            session_cookie("SID=abc; HttpOnly; path=/").as_deref(),
            Some("SID=abc")
        );
        assert_eq!(
            session_cookie("  QBT_SID_8080=abc123 ; path=/").as_deref(),
            Some("QBT_SID_8080=abc123")
        );
        assert_eq!(session_cookie("SID="), None);
        assert_eq!(session_cookie("QBT_SID_8080=; path=/"), None);
        assert_eq!(session_cookie("SID"), None);
        assert_eq!(session_cookie("OTHER=abc; path=/"), None);
        assert_eq!(session_cookie("OTHER; SID=abc"), None);
    }

    #[tokio::test]
    async fn a_5_2_login_cookie_is_kept_under_its_own_name() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("set-cookie", "PROXY_SESSION=proxy; path=/")
                    .append_header("set-cookie", "QBT_SID_8080=abc123; HttpOnly; path=/")
                    .set_body_string("Ok."),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .and(header("cookie", "QBT_SID_8080=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5.2.0"))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, Default::default()).test().await.as_deref(),
            Ok("v5.2.0")
        );
    }

    #[tokio::test]
    async fn a_clearing_cookie_before_the_real_one_is_skipped() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("set-cookie", "QBT_SID_8080=; HttpOnly; path=/")
                    .append_header("set-cookie", "QBT_SID_8080=abc123; HttpOnly; path=/")
                    .set_body_string("Ok."),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .and(header("cookie", "QBT_SID_8080=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5.2.0"))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, Default::default()).test().await.as_deref(),
            Ok("v5.2.0")
        );
    }

    #[tokio::test]
    async fn a_204_login_without_a_cookie_works_for_localhost_bypass() {
        let server = MockServer::start().await;
        login_answer(&server, ResponseTemplate::new(204)).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5.2.0"))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, Default::default()).test().await.as_deref(),
            Ok("v5.2.0")
        );
    }

    #[tokio::test]
    async fn a_login_without_cookie_works_for_localhost_bypass() {
        let server = MockServer::start().await;
        login_answer(&server, ResponseTemplate::new(200).set_body_string("Ok.")).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5.0.0"))
            .mount(&server)
            .await;
        assert_eq!(client(&server, "").test().await.as_deref(), Ok("v5.0.0"));
    }

    #[tokio::test]
    async fn a_refused_address_is_not_called() {
        let client = QbClient::new(
            OutboundClient::new().unwrap(),
            "http://169.254.169.254",
            QbAuth::Password {
                username: "u".into(),
                password: "p".into(),
            },
        );
        assert_eq!(client.test().await, Err(QbError::Url(UrlError::Address)));
    }

    #[test]
    fn debug_hides_the_password_and_the_key() {
        let client = QbClient::new(
            OutboundClient::new().unwrap(),
            "http://q",
            QbAuth::Password {
                username: "admin".into(),
                password: "hunter2".into(),
            },
        );
        assert!(!format!("{client:?}").contains("hunter2"));
        let client = QbClient::new(
            OutboundClient::new().unwrap(),
            "http://q",
            QbAuth::ApiKey("qbt_secretsecretsecretsecret1234".into()),
        );
        assert!(!format!("{client:?}").contains("qbt_"));
    }

    #[tokio::test]
    async fn an_api_key_goes_in_a_bearer_header_and_no_login_is_made() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .and(header("authorization", "Bearer qbt_abc"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5.2.0"))
            .mount(&server)
            .await;
        assert_eq!(
            key_client(&server, "qbt_abc").test().await.as_deref(),
            Ok("v5.2.0")
        );
    }

    #[tokio::test]
    async fn a_refused_api_key_is_named() {
        for status in [401, 403] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v2/app/version"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            assert_eq!(
                key_client(&server, "qbt_bad").test().await,
                Err(QbError::ApiKey),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn an_unexpected_answer_names_the_step_status_and_body() {
        let server = MockServer::start().await;
        login_answer(&server, ResponseTemplate::new(200).set_body_string("Ok.")).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .respond_with(ResponseTemplate::new(404).set_body_string(
                "Not
Found",
            ))
            .mount(&server)
            .await;
        let Err(QbError::Unavailable(reason)) = client(&server, "x").test().await else {
            panic!("expected an unavailable error");
        };
        assert_eq!(
            reason,
            "the version call answered HTTP 404 Not Found: Not Found"
        );

        let server = MockServer::start().await;
        login_answer(&server, ResponseTemplate::new(500)).await;
        let Err(QbError::Unavailable(reason)) = client(&server, "x").test().await else {
            panic!("expected an unavailable error");
        };
        assert_eq!(reason, "the login answered HTTP 500 Internal Server Error");
    }

    const INFO: &str = include_str!("../../../fixtures/qbittorrent/torrents_info.json");
    const PROPERTIES: &str = include_str!("../../../fixtures/qbittorrent/torrent_properties.json");
    const CATEGORIES: &str = include_str!("../../../fixtures/qbittorrent/categories.json");
    const VERSION_V4: &str = include_str!("../../../fixtures/qbittorrent/version_v4.txt");
    const VERSION_V5: &str = include_str!("../../../fixtures/qbittorrent/version_v5.txt");
    const RECHECK_V4: &str =
        include_str!("../../../fixtures/qbittorrent/torrents_info_recheck_v4.json");
    const RECHECK_V5: &str =
        include_str!("../../../fixtures/qbittorrent/torrents_info_recheck_v5.json");
    const CHECKING: &str =
        include_str!("../../../fixtures/qbittorrent/torrents_info_checking.json");
    const PRECHECK_V4: &str =
        include_str!("../../../fixtures/qbittorrent/torrents_info_precheck_v4.json");
    const PRECHECK_V5: &str =
        include_str!("../../../fixtures/qbittorrent/torrents_info_precheck_v5.json");
    const EMPTY: &str = "[]";

    const OURS: &str = "8c212779b4abde7c6bc608063a0d008b7e40ce32";
    const OURS_TOO: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    const SONARR: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f001020304";
    const UNCATEGORISED: &str = "ffeeddccbbaa99887766554433221100ffeeddcc";

    /// A client that answers every login with `SID=abc123`.
    async fn logged_in(server: &MockServer) -> QbClient {
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=abc123; HttpOnly; path=/")
                    .set_body_string("Ok."),
            )
            .mount(server)
            .await;
        client(server, "pw")
    }

    /// `torrents/info` answers the fixture, which holds torrents of other
    /// categories and one without a category, whatever the filter says.
    async fn info_answer(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(INFO))
            .mount(server)
            .await;
    }

    async fn categories_answer(server: &MockServer, body: &str) {
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/categories"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(server)
            .await;
    }

    async fn version_answer(server: &MockServer, body: &str) {
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(server)
            .await;
    }

    async fn add_answer(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(server)
            .await;
    }

    async fn recheck_answer(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(server)
            .await;
    }

    /// Answers the `torrents/info` calls of one category in order. The last
    /// answer repeats for any remaining call.
    async fn info_responses(server: &MockServer, responses: &[&str]) {
        for (index, body) in responses.iter().enumerate() {
            let mock = Mock::given(method("GET"))
                .and(path("/api/v2/torrents/info"))
                .and(query_param("category", "unseenarr"))
                .and(header("cookie", "SID=abc123"))
                .respond_with(ResponseTemplate::new(200).set_body_string(*body));
            let mock = if index + 1 < responses.len() {
                mock.up_to_n_times(1)
            } else {
                mock
            };
            mock.mount(server).await;
        }
    }

    fn fast_poll() -> RecheckPoll {
        RecheckPoll {
            deadline: Duration::from_millis(50),
            delay: Duration::from_millis(1),
            grace: Duration::from_millis(10),
            max_errors: 1,
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct MultipartPart {
        filename: Option<String>,
        content_type: Option<String>,
        body: String,
    }

    async fn multipart_fields(server: &MockServer) -> BTreeMap<String, MultipartPart> {
        let request = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .find(|request| request.url.path() == "/api/v2/torrents/add")
            .expect("an add request");
        let content_type = request
            .headers
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let boundary = content_type
            .split("boundary=")
            .nth(1)
            .unwrap()
            .trim_matches('"')
            .to_owned();
        let body = String::from_utf8(request.body).unwrap();
        let marker = format!("--{boundary}");
        let mut fields = BTreeMap::new();
        for chunk in body.split(&marker).skip(1) {
            let chunk = chunk.strip_prefix("\r\n").unwrap_or(chunk);
            let chunk = chunk.strip_suffix("--\r\n").unwrap_or(chunk);
            let chunk = chunk.strip_suffix("--").unwrap_or(chunk);
            let Some((headers, content)) = chunk.split_once("\r\n\r\n") else {
                continue;
            };
            let content = content.strip_suffix("\r\n").unwrap_or(content);
            let mut name = None;
            let mut filename = None;
            let mut part_type = None;
            for line in headers.lines() {
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("content-disposition:") {
                    for piece in line.split(';') {
                        let piece = piece.trim();
                        if let Some(value) = piece.strip_prefix("name=") {
                            name = Some(value.trim_matches('"').to_owned());
                        } else if let Some(value) = piece.strip_prefix("filename=") {
                            filename = Some(value.trim_matches('"').to_owned());
                        }
                    }
                } else if lower.starts_with("content-type:") {
                    part_type = Some(line.split_once(':').unwrap().1.trim().to_owned());
                }
            }
            if let Some(name) = name {
                fields.insert(
                    name,
                    MultipartPart {
                        filename,
                        content_type: part_type,
                        body: content.to_owned(),
                    },
                );
            }
        }
        fields
    }

    fn existing<'a>(
        category: &'a str,
        save_path: &'a str,
        tags: &'a [String],
        content_layout: ContentLayout,
        start: bool,
    ) -> ExistingTorrent<'a> {
        ExistingTorrent {
            save_path,
            category,
            tags,
            content_layout,
            start,
        }
    }

    async fn requests_to(server: &MockServer, url_path: &str) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.url.path() == url_path)
            .map(|request| String::from_utf8(request.body).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn the_list_holds_only_the_category_and_reads_the_content_path() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        info_answer(&server).await;
        let torrents = client.torrents("unseenarr").await.unwrap();
        let hashes: Vec<_> = torrents.iter().map(|t| t.hash.as_str()).collect();
        assert_eq!(hashes, [OURS, OURS_TOO]);
        assert_eq!(
            torrents[0].content_path,
            "/downloads/Movie.2024.1080p.BluRay.x264-GRP"
        );
        assert_eq!(torrents[0].state, "stalledUP");
        assert_eq!(torrents[1].progress, 0.5);
        assert_eq!(torrents[1].eta, 410);
    }

    #[tokio::test]
    async fn an_empty_category_is_refused_before_any_call() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        assert!(client.torrents("").await.is_err());
        assert!(client.add(" ", "magnet:?xt=urn:btih:abc").await.is_err());
        assert!(
            client
                .delete("", &[UNCATEGORISED.into()], true, |_| true)
                .await
                .is_err()
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn properties_answer_for_our_torrent_and_not_for_another_category() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        info_answer(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/properties"))
            .and(query_param("hash", OURS))
            .respond_with(ResponseTemplate::new(200).set_body_string(PROPERTIES))
            .expect(1)
            .mount(&server)
            .await;
        let properties = client
            .properties("unseenarr", &OURS.to_ascii_uppercase())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(properties.save_path, "/downloads");
        assert_eq!(properties.total_size, 4_294_967_296);
        assert_eq!(properties.completion_date, 1_735_703_600);
        // Another category and no category: no properties call at all.
        for other in [SONARR, UNCATEGORISED, "unknown"] {
            assert_eq!(
                client.properties("unseenarr", other).await,
                Ok(None),
                "{other}"
            );
        }
    }

    #[tokio::test]
    async fn a_magnet_creates_the_missing_category_and_leaves_the_save_path() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        categories_answer(
            &server,
            r#"{"tv-sonarr":{"name":"tv-sonarr","savePath":"/tv"}}"#,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/createCategory"))
            .and(body_string_contains("category=unseenarr"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(&server)
            .await;
        let magnet = format!("magnet:?xt=urn:btih:{}&dn=Movie", OURS.to_ascii_uppercase());
        assert_eq!(
            client.add("unseenarr", &magnet).await,
            Ok(Some(OURS.to_owned()))
        );
        let added = requests_to(&server, "/api/v2/torrents/add").await;
        assert_eq!(added.len(), 1);
        assert!(added[0].contains("category=unseenarr"));
        assert!(added[0].contains("urls=magnet%3A%3Fxt%3Durn%3Abtih%3A"));
        assert!(!added[0].to_ascii_lowercase().contains("savepath"));
        let created = requests_to(&server, "/api/v2/torrents/createCategory").await;
        assert!(!created[0].to_ascii_lowercase().contains("savepath"));
    }

    #[tokio::test]
    async fn a_torrent_file_is_uploaded_as_multipart_with_its_category() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        categories_answer(&server, CATEGORIES).await;
        let torrent = b"d4:infod4:name4:testee";
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .and(body_string_contains("name=\"torrents\""))
            .and(body_string_contains("filename=\"The.Matrix.torrent\""))
            .and(body_string_contains("d4:infod4:name4:testee"))
            .and(body_string_contains("name=\"category\""))
            .and(body_string_contains("unseenarr"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            client
                .add_file("unseenarr", "The.Matrix.torrent", torrent)
                .await,
            Ok(())
        );
        let added = requests_to(&server, "/api/v2/torrents/add").await;
        assert_eq!(added.len(), 1);
        assert!(!added[0].contains("http://"));
        assert!(!added[0].contains("/api/v2"));

        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        categories_answer(&server, CATEGORIES).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
            .mount(&server)
            .await;
        assert_eq!(
            client
                .add_file("unseenarr", "The.Matrix.torrent", torrent)
                .await,
            Err(QbError::Rejected)
        );
    }

    #[tokio::test]
    async fn an_existing_category_is_not_created_again() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        categories_answer(&server, CATEGORIES).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/createCategory"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&server)
            .await;
        // A torrent URL: qBittorrent fetches it, so there is no hash yet.
        assert_eq!(
            client
                .add(
                    "unseenarr",
                    "https://tracker.example.org/download/1.torrent?key=k"
                )
                .await,
            Ok(None)
        );
    }

    #[tokio::test]
    async fn a_refused_or_unsupported_add_is_a_release_error() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        categories_answer(&server, CATEGORIES).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
            .mount(&server)
            .await;
        assert!(matches!(
            client
                .add("unseenarr", "https://example.org/1.torrent")
                .await,
            Err(QbError::Rejected)
        ));
        // A file path is never passed on to the client.
        assert!(matches!(
            client.add("unseenarr", "file:///etc/passwd").await,
            Err(QbError::Release(_))
        ));
        assert!(matches!(
            client.add("unseenarr", "not a url").await,
            Err(QbError::Release(_))
        ));
        // qBittorrent fetches a torrent URL itself, so a URL in a blocked
        // address class never reaches it (docs/11).
        for url in [
            "http://169.254.169.254/1.torrent",
            "http://[fe80::1]/1.torrent",
            "http://0.0.0.0/1.torrent",
            "http://255.255.255.255/1.torrent",
            "http://224.0.0.1/1.torrent",
            "http://[ff02::1]/1.torrent",
        ] {
            assert_eq!(
                client.add("unseenarr", url).await,
                Err(QbError::Release(UrlError::Address.to_string())),
                "{url}"
            );
        }
        assert_eq!(requests_to(&server, "/api/v2/torrents/add").await.len(), 1);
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
            let client = logged_in(&server).await;
            categories_answer(&server, CATEGORIES).await;
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/add"))
                .respond_with(ResponseTemplate::new(status).set_body_string("no"))
                .mount(&server)
                .await;
            let error = client
                .add("unseenarr", "https://example.org/1.torrent")
                .await
                .unwrap_err();
            if release {
                assert!(matches!(error, QbError::Release(_)), "{status}: {error}");
            } else {
                assert!(
                    matches!(error, QbError::Unavailable(_)),
                    "{status}: {error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn delete_touches_only_our_torrents_and_reports_them() {
        for delete_files in [true, false] {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            info_answer(&server).await;
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/delete"))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;
            let asked: Vec<String> = [OURS, SONARR, UNCATEGORISED, "all", "x|y"]
                .map(String::from)
                .into();
            assert_eq!(
                client
                    .delete("unseenarr", &asked, delete_files, |_| true)
                    .await,
                Ok(vec![OURS.to_owned()])
            );
            let sent = requests_to(&server, "/api/v2/torrents/delete").await;
            assert_eq!(sent, [format!("hashes={OURS}&deleteFiles={delete_files}")]);
        }
    }

    #[tokio::test]
    async fn delete_without_a_torrent_of_ours_sends_nothing() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        info_answer(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let asked = [SONARR.to_owned(), UNCATEGORISED.to_owned()];
        assert_eq!(
            client.delete("unseenarr", &asked, true, |_| true).await,
            Ok(vec![])
        );
    }

    #[tokio::test]
    async fn an_expired_session_logs_in_again_without_failing_the_call() {
        let server = MockServer::start().await;
        // The first login hands out a cookie that qBittorrent then forgets.
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=old; path=/")
                    .set_body_string("Ok."),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=new; path=/")
                    .set_body_string("Ok."),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(header("cookie", "SID=old"))
            .respond_with(ResponseTemplate::new(403).set_body_string("Forbidden"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(header("cookie", "SID=new"))
            .respond_with(ResponseTemplate::new(200).set_body_string(INFO))
            .mount(&server)
            .await;
        let client = client(&server, "pw");
        assert_eq!(client.torrents("unseenarr").await.unwrap().len(), 2);
        // The new cookie is kept: no third login.
        assert_eq!(client.torrents("unseenarr").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_session_is_reused_between_calls() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=abc123; path=/")
                    .set_body_string("Ok."),
            )
            .expect(1)
            .mount(&server)
            .await;
        info_answer(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/version"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5.0.0"))
            .mount(&server)
            .await;
        let client = client(&server, "pw");
        client.torrents("unseenarr").await.unwrap();
        client.torrents("unseenarr").await.unwrap();
        assert_eq!(client.test().await.as_deref(), Ok("v5.0.0"));
    }

    #[tokio::test]
    async fn a_403_on_a_5_2_cookie_logs_in_again() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "QBT_SID_8080=old; path=/")
                    .set_body_string("Ok."),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "QBT_SID_8080=new; path=/")
                    .set_body_string("Ok."),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(header("cookie", "QBT_SID_8080=old"))
            .respond_with(ResponseTemplate::new(403).set_body_string("Forbidden"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(header("cookie", "QBT_SID_8080=new"))
            .respond_with(ResponseTemplate::new(200).set_body_string(INFO))
            .mount(&server)
            .await;
        let client = client(&server, Default::default());
        assert_eq!(client.torrents("unseenarr").await.unwrap().len(), 2);
        assert_eq!(client.torrents("unseenarr").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_401_on_a_password_call_is_wrong_credentials() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        assert_eq!(
            client.torrents("unseenarr").await,
            Err(QbError::Credentials)
        );
    }

    #[tokio::test]
    async fn a_403_after_a_fresh_login_is_wrong_credentials() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        assert_eq!(
            client.torrents("unseenarr").await,
            Err(QbError::Credentials)
        );
        // One retry, not a loop: two logins in all.
        assert_eq!(requests_to(&server, "/api/v2/auth/login").await.len(), 2);
    }

    #[tokio::test]
    async fn an_api_key_client_lists_with_the_bearer_header() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(header("authorization", "Bearer qbt_abc"))
            .respond_with(ResponseTemplate::new(200).set_body_string(INFO))
            .mount(&server)
            .await;
        let client = key_client(&server, "qbt_abc");
        assert_eq!(client.torrents("unseenarr").await.unwrap().len(), 2);
        assert!(requests_to(&server, "/api/v2/auth/login").await.is_empty());
    }

    #[tokio::test]
    async fn a_list_that_is_not_json_is_unavailable() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
            .mount(&server)
            .await;
        assert_eq!(
            client.torrents("unseenarr").await,
            Err(QbError::Unavailable(
                "the torrent list did not answer with JSON".to_owned()
            ))
        );
    }

    #[test]
    fn a_magnet_hash_is_hex_or_base32() {
        let hex = "0123456789abcdef0123456789abcdef01234567";
        let base32 = "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH";
        for link in [
            format!("magnet:?xt=urn:btih:{hex}&dn=x"),
            format!("magnet:?dn=x&xt=urn:BTIH:{}", hex.to_ascii_uppercase()),
            format!("magnet:?xt=urn:btih:{base32}"),
            format!("magnet:?xt=urn:btih:{}", base32.to_ascii_lowercase()),
        ] {
            assert_eq!(magnet_hash(&link).as_deref(), Some(hex), "{link}");
        }
        for link in [
            "magnet:?xt=urn:btmh:1220abcd",
            "magnet:?xt=urn:btih:zz",
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef0123456g",
            "https://example.org/?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
            "nonsense",
        ] {
            assert_eq!(magnet_hash(link), None, "{link}");
        }
        let v2 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            magnet_hash(&format!("magnet:?xt=urn:btmh:1220{v2}")).as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
    }

    #[test]
    fn a_hybrid_magnet_prefers_the_btmh_hash_in_either_order() {
        let btih = "0123456789abcdef0123456789abcdef01234567";
        let v2 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let expected = "fedcba9876543210fedcba9876543210fedcba98";
        for link in [
            format!("magnet:?xt=urn:btih:{btih}&xt=urn:btmh:1220{v2}"),
            format!("magnet:?xt=urn:btmh:1220{v2}&xt=urn:btih:{btih}"),
            format!("magnet:?xt=urn:BTIH:{btih}&xt=urn:BTMH:1220{v2}"),
        ] {
            assert_eq!(magnet_hash(&link).as_deref(), Some(expected), "{link}");
        }
        // A malformed btmh does not hide a valid btih.
        assert_eq!(
            magnet_hash(&format!("magnet:?xt=urn:btmh:1220abcd&xt=urn:btih:{btih}")).as_deref(),
            Some(btih)
        );
    }

    fn finished_torrent(state: &str, progress: f64) -> Torrent {
        Torrent {
            hash: OURS.into(),
            name: "Movie".into(),
            category: "unseenarr".into(),
            state: state.into(),
            progress,
            size: 1_000,
            amount_left: 0,
            dlspeed: 0,
            eta: 0,
            ratio: 1.5,
            seeding_time: 3_600,
            ..Default::default()
        }
    }

    #[test]
    fn only_active_upload_states_are_seeding() {
        for state in ["uploading", "stalledUP", "forcedUP"] {
            assert!(finished_torrent(state, 1.0).is_seeding(), "{state}");
        }
        for state in [
            "queuedUP",
            "pausedUP",
            "stoppedUP",
            "downloading",
            "stalledDL",
            "error",
            "missingFiles",
        ] {
            assert!(!finished_torrent(state, 1.0).is_seeding(), "{state}");
        }
        assert!(!finished_torrent("uploading", 0.9).is_seeding());
    }

    #[test]
    fn complete_for_seeding_states_include_queued_paused_and_stopped() {
        for state in [
            "uploading",
            "stalledUP",
            "forcedUP",
            "queuedUP",
            "pausedUP",
            "stoppedUP",
        ] {
            assert!(
                finished_torrent(state, 1.0).is_complete_for_seeding(),
                "{state}"
            );
        }
        for state in ["downloading", "pausedDL", "checkingUP", "error"] {
            assert!(
                !finished_torrent(state, 1.0).is_complete_for_seeding(),
                "{state}"
            );
        }
        assert!(!finished_torrent("pausedUP", 0.9).is_complete_for_seeding());
    }

    #[test]
    fn stalled_upload_with_ratio_reached_is_not_finished() {
        let mut torrent = finished_torrent("stalledUP", 1.0);
        torrent.ratio_limit = Some(1.0);
        assert!(!torrent.seeding_finished());
    }

    #[test]
    fn paused_upload_with_per_torrent_ratio_limit_reached_is_finished() {
        let mut torrent = finished_torrent("pausedUP", 1.0);
        torrent.ratio_limit = Some(1.0);
        assert!(torrent.seeding_finished());
    }

    #[test]
    fn stopped_upload_with_global_time_limit_reached_is_finished() {
        let mut torrent = finished_torrent("stoppedUP", 1.0);
        torrent.seeding_time = 86_400;
        torrent.seeding_time_limit = Some(-2);
        torrent.max_seeding_time = Some(1_440);
        assert!(torrent.seeding_finished());
    }

    #[test]
    fn stopped_upload_before_the_global_time_limit_is_not_finished() {
        let mut torrent = finished_torrent("stoppedUP", 1.0);
        torrent.seeding_time = 86_399;
        torrent.seeding_time_limit = Some(-2);
        torrent.max_seeding_time = Some(1_440);
        assert!(!torrent.seeding_finished());
    }

    #[test]
    fn paused_upload_with_global_ratio_limit_reached_is_finished() {
        let mut torrent = finished_torrent("pausedUP", 1.0);
        torrent.ratio = 1.5;
        torrent.ratio_limit = Some(-2.0);
        torrent.max_ratio = Some(1.0);
        assert!(torrent.seeding_finished());
    }

    #[test]
    fn stopped_upload_with_per_torrent_time_limit_reached_is_finished() {
        let mut torrent = finished_torrent("stoppedUP", 1.0);
        torrent.seeding_time = 86_400;
        torrent.seeding_time_limit = Some(1_440);
        assert!(torrent.seeding_finished());
    }

    #[test]
    fn stopped_upload_before_the_per_torrent_time_limit_is_not_finished() {
        let mut torrent = finished_torrent("stoppedUP", 1.0);
        torrent.seeding_time = 86_399;
        torrent.seeding_time_limit = Some(1_440);
        assert!(!torrent.seeding_finished());
    }

    #[test]
    fn paused_upload_below_the_ratio_limit_is_not_finished() {
        let mut torrent = finished_torrent("pausedUP", 1.0);
        torrent.ratio = 0.5;
        torrent.ratio_limit = Some(1.0);
        assert!(!torrent.seeding_finished());
    }

    #[test]
    fn uploading_past_the_limits_is_not_finished() {
        let mut torrent = finished_torrent("uploading", 1.0);
        torrent.ratio_limit = Some(1.0);
        assert!(!torrent.seeding_finished());
    }

    #[test]
    fn paused_upload_without_a_limit_is_not_finished() {
        let torrent = finished_torrent("pausedUP", 1.0);
        assert!(!torrent.seeding_finished());
        let mut torrent = finished_torrent("pausedUP", 1.0);
        torrent.ratio_limit = Some(-1.0);
        torrent.seeding_time_limit = Some(-1);
        assert!(!torrent.seeding_finished());
    }

    #[test]
    fn stopped_upload_below_full_progress_is_not_finished() {
        let mut torrent = finished_torrent("stoppedUP", 0.9);
        torrent.ratio_limit = Some(1.0);
        assert!(!torrent.seeding_finished());
    }

    #[test]
    fn stopped_upload_with_nan_progress_is_not_finished() {
        let mut torrent = finished_torrent("stoppedUP", f64::NAN);
        torrent.ratio_limit = Some(1.0);
        assert!(!torrent.seeding_finished());
    }

    fn torrent_json(state: &str) -> String {
        format!(
            r#"[{{"hash":"{OURS}","name":"Movie","category":"unseenarr","state":"{state}","progress":1.0,"ratio":1.5,"ratio_limit":1.0}}]"#
        )
    }

    /// Two `torrents/info` answers in order: the first listing is consumed by
    /// the sweep, the second by the re-list inside `delete`.
    async fn info_sequence(server: &MockServer, first: String, second: String) {
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(first))
            .up_to_n_times(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(second))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn delete_with_seeding_finished_skips_torrent_resumed_after_first_listing() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        info_sequence(&server, torrent_json("pausedUP"), torrent_json("stalledUP")).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let first = client.torrents("unseenarr").await.unwrap();
        assert_eq!(first.len(), 1);
        assert!(first[0].seeding_finished());
        let deleted = client
            .delete(
                "unseenarr",
                &[OURS.to_owned()],
                true,
                Torrent::seeding_finished,
            )
            .await
            .unwrap();
        assert!(deleted.is_empty());
        assert!(
            requests_to(&server, "/api/v2/torrents/delete")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn delete_with_seeding_finished_removes_torrent_still_finished_at_delete_listing() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        info_sequence(&server, torrent_json("pausedUP"), torrent_json("pausedUP")).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let first = client.torrents("unseenarr").await.unwrap();
        assert_eq!(first.len(), 1);
        assert!(first[0].seeding_finished());
        let deleted = client
            .delete(
                "unseenarr",
                &[OURS.to_owned()],
                true,
                Torrent::seeding_finished,
            )
            .await
            .unwrap();
        assert_eq!(deleted, [OURS.to_owned()]);
        assert_eq!(
            requests_to(&server, "/api/v2/torrents/delete").await,
            [format!("hashes={OURS}&deleteFiles=true")]
        );
    }

    #[test]
    fn the_qbittorrent_major_version_is_read_from_the_version_text() {
        assert_eq!(parse_major_version("v4.6.7"), Some(4));
        assert_eq!(parse_major_version("5.3.1"), Some(5));
        assert_eq!(parse_major_version("V5.0.0beta1"), Some(5));
        assert_eq!(parse_major_version("  v4.6.2\n"), Some(4));
        assert_eq!(parse_major_version("unknown"), None);
        assert_eq!(parse_major_version(""), None);
    }

    #[test]
    fn the_content_layout_names_match_qbittorrent() {
        assert_eq!(ContentLayout::Original.as_str(), "Original");
        assert_eq!(ContentLayout::Subfolder.as_str(), "Subfolder");
        assert_eq!(ContentLayout::NoSubfolder.as_str(), "NoSubfolder");
    }

    #[test]
    fn the_checking_states_are_not_finished() {
        for state in ["checkingUP", "checkingDL", "checkingResumeData"] {
            assert!(finished_torrent(state, 0.0).is_checking(), "{state}");
        }
        for state in [
            "pausedUP",
            "pausedDL",
            "stoppedUP",
            "stoppedDL",
            "downloading",
            "uploading",
            "moving",
        ] {
            assert!(!finished_torrent(state, 1.0).is_checking(), "{state}");
        }
    }

    #[tokio::test]
    async fn the_shaped_recheck_flow_covers_qbittorrent_4_and_5() {
        let cases = [
            (
                VERSION_V4,
                RECHECK_V4,
                "paused",
                "/api/v2/torrents/resume",
                "/api/v2/torrents/start",
            ),
            (
                VERSION_V5,
                RECHECK_V5,
                "stopped",
                "/api/v2/torrents/start",
                "/api/v2/torrents/resume",
            ),
        ];
        for (version, info, stopped_field, start_path, other_path) in cases {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            version_answer(&server, version).await;
            categories_answer(&server, CATEGORIES).await;
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/add"))
                .and(body_string_contains("name=\"torrents\""))
                .and(body_string_contains("filename=\"Movie.torrent\""))
                .and(body_string_contains("d4:infod4:name4:testee"))
                .and(body_string_contains("name=\"category\""))
                .and(body_string_contains("unseenarr"))
                .and(body_string_contains("name=\"savepath\""))
                .and(body_string_contains(
                    "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                ))
                .and(body_string_contains("name=\"tags\""))
                .and(body_string_contains("cross-seed,tracker"))
                .and(body_string_contains("name=\"contentLayout\""))
                .and(body_string_contains("Subfolder"))
                .and(body_string_contains("name=\"autoTMM\""))
                .and(body_string_contains(format!("name=\"{stopped_field}\"")))
                .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/recheck"))
                .and(body_string_contains(format!("hashes={OURS}")))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path(start_path))
                .and(body_string_contains(format!("hashes={OURS}")))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;
            info_responses(&server, &[EMPTY, info, CHECKING, info]).await;
            let tags = vec!["cross-seed".to_owned(), "tracker".to_owned()];
            let result = client
                .add_existing(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS,
                    &existing(
                        "unseenarr",
                        "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                        &tags,
                        ContentLayout::Subfolder,
                        true,
                    ),
                )
                .await;
            assert_eq!(
                result,
                Ok(RecheckResult::Complete { started: true }),
                "{version}"
            );
            let added = requests_to(&server, "/api/v2/torrents/add").await;
            assert_eq!(added.len(), 1);
            let fields = multipart_fields(&server).await;
            let names: Vec<&str> = fields.keys().map(String::as_str).collect();
            let mut expected_names = vec![
                "autoTMM",
                "category",
                "contentLayout",
                "savepath",
                "tags",
                "torrents",
            ];
            expected_names.push(stopped_field);
            expected_names.sort_unstable();
            assert_eq!(names, expected_names, "{version}");
            assert_eq!(fields["autoTMM"].body, "false", "{version}");
            assert_eq!(fields["category"].body, "unseenarr", "{version}");
            assert_eq!(fields["contentLayout"].body, "Subfolder", "{version}");
            assert_eq!(
                fields["savepath"].body,
                "/downloads/Movie.2024.1080p.BluRay.x264-GRP"
            );
            assert_eq!(fields["tags"].body, "cross-seed,tracker", "{version}");
            assert_eq!(fields[stopped_field].body, "true", "{version}");
            assert_eq!(
                fields["torrents"].filename.as_deref(),
                Some("Movie.torrent")
            );
            assert_eq!(
                fields["torrents"].content_type.as_deref(),
                Some("application/x-bittorrent"),
                "{version}"
            );
            assert_eq!(fields["torrents"].body, "d4:infod4:name4:testee");
            assert!(
                requests_to(&server, other_path).await.is_empty(),
                "{version}"
            );
        }
    }

    #[tokio::test]
    async fn a_torrent_under_full_progress_after_the_recheck_stays_stopped() {
        let cases = [
            (VERSION_V4, RECHECK_V4, "/api/v2/torrents/resume"),
            (VERSION_V5, RECHECK_V5, "/api/v2/torrents/start"),
        ];
        for (version, info, start_path) in cases {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            version_answer(&server, version).await;
            categories_answer(&server, CATEGORIES).await;
            add_answer(&server).await;
            recheck_answer(&server).await;
            Mock::given(method("POST"))
                .and(path(start_path))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            info_responses(&server, &[EMPTY, info, CHECKING, info]).await;
            let tags = vec!["cross-seed".to_owned(), "tracker".to_owned()];
            let result = client
                .add_existing_with(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS_TOO,
                    &existing(
                        "unseenarr",
                        "/downloads/Other.Movie.2023.2160p.WEB-DL-GRP",
                        &tags,
                        ContentLayout::NoSubfolder,
                        true,
                    ),
                    fast_poll(),
                )
                .await;
            assert_eq!(
                result,
                Ok(RecheckResult::Incomplete { progress: 0.75 }),
                "{version}"
            );
            assert!(
                requests_to(&server, start_path).await.is_empty(),
                "{version}"
            );
        }
    }

    #[tokio::test]
    async fn a_complete_torrent_starts_only_when_the_caller_asks() {
        let cases = [
            (VERSION_V4, RECHECK_V4, "/api/v2/torrents/resume"),
            (VERSION_V5, RECHECK_V5, "/api/v2/torrents/start"),
        ];
        for (version, info, start_path) in cases {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            version_answer(&server, version).await;
            categories_answer(&server, CATEGORIES).await;
            add_answer(&server).await;
            recheck_answer(&server).await;
            Mock::given(method("POST"))
                .and(path(start_path))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            info_responses(&server, &[EMPTY, info, CHECKING, info]).await;
            let tags = vec!["cross-seed".to_owned()];
            let result = client
                .add_existing(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS,
                    &existing(
                        "unseenarr",
                        "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                        &tags,
                        ContentLayout::Original,
                        false,
                    ),
                )
                .await;
            assert_eq!(
                result,
                Ok(RecheckResult::Complete { started: false }),
                "{version}"
            );
            assert!(
                requests_to(&server, start_path).await.is_empty(),
                "{version}"
            );
        }
    }

    #[tokio::test]
    async fn a_torrent_not_in_the_category_is_never_rechecked() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        version_answer(&server, VERSION_V4).await;
        categories_answer(&server, CATEGORIES).await;
        add_answer(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        info_responses(&server, &[EMPTY]).await;
        let tags = vec!["cross-seed".to_owned()];
        let result = client
            .add_existing_with(
                "Show.torrent",
                b"d4:infod4:name4:testee",
                SONARR,
                &existing(
                    "unseenarr",
                    "/downloads/Show.S01E01",
                    &tags,
                    ContentLayout::Original,
                    true,
                ),
                fast_poll(),
            )
            .await;
        assert_eq!(
            result,
            Err(QbError::Unavailable(
                "the added torrent did not appear in the category".to_owned()
            ))
        );
        assert!(
            requests_to(&server, "/api/v2/torrents/recheck")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_recheck_that_does_not_finish_is_an_error_and_never_starts() {
        let cases = [
            (VERSION_V4, RECHECK_V4, "/api/v2/torrents/resume"),
            (VERSION_V5, RECHECK_V5, "/api/v2/torrents/start"),
        ];
        for (version, info, start_path) in cases {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            version_answer(&server, version).await;
            categories_answer(&server, CATEGORIES).await;
            add_answer(&server).await;
            recheck_answer(&server).await;
            Mock::given(method("POST"))
                .and(path(start_path))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            info_responses(&server, &[EMPTY, info, CHECKING]).await;
            let tags = vec!["cross-seed".to_owned()];
            let result = client
                .add_existing_with(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS,
                    &existing(
                        "unseenarr",
                        "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                        &tags,
                        ContentLayout::Original,
                        true,
                    ),
                    fast_poll(),
                )
                .await;
            assert_eq!(
                result,
                Err(QbError::Unavailable(
                    "the recheck did not finish".to_owned()
                )),
                "{version}"
            );
            assert!(
                requests_to(&server, start_path).await.is_empty(),
                "{version}"
            );
        }
    }

    #[tokio::test]
    async fn add_existing_refuses_an_empty_category_or_save_path_before_any_call() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        let tags = vec!["cross-seed".to_owned()];
        for (category, save_path) in [
            ("", "/downloads"),
            (" ", "/downloads"),
            ("unseenarr", ""),
            ("unseenarr", "  "),
        ] {
            let result = client
                .add_existing_with(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS,
                    &existing(category, save_path, &tags, ContentLayout::Original, false),
                    fast_poll(),
                )
                .await;
            assert!(
                matches!(result, Err(QbError::Unavailable(_))),
                "{category:?} {save_path:?}"
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refused_add_on_existing_files_stops_before_the_recheck() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        version_answer(&server, VERSION_V4).await;
        categories_answer(&server, CATEGORIES).await;
        info_responses(&server, &[EMPTY]).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let tags = vec!["cross-seed".to_owned()];
        let result = client
            .add_existing_with(
                "Movie.torrent",
                b"d4:infod4:name4:testee",
                OURS,
                &existing(
                    "unseenarr",
                    "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                    &tags,
                    ContentLayout::Original,
                    true,
                ),
                fast_poll(),
            )
            .await;
        assert_eq!(result, Err(QbError::Rejected));
        assert!(
            requests_to(&server, "/api/v2/torrents/recheck")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn an_unknown_qbittorrent_version_is_an_error() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        version_answer(&server, "unknown").await;
        let tags = vec!["cross-seed".to_owned()];
        let result = client
            .add_existing_with(
                "Movie.torrent",
                b"d4:infod4:name4:testee",
                OURS,
                &existing(
                    "unseenarr",
                    "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                    &tags,
                    ContentLayout::Original,
                    true,
                ),
                fast_poll(),
            )
            .await;
        let Err(QbError::Unavailable(reason)) = result else {
            panic!("expected an unavailable error");
        };
        assert!(reason.contains("unknown version"), "{reason}");
        assert!(
            requests_to(&server, "/api/v2/torrents/add")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_torrent_already_in_the_category_is_refused_before_upload() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        version_answer(&server, VERSION_V4).await;
        categories_answer(&server, CATEGORIES).await;
        info_responses(&server, &[RECHECK_V4]).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/resume"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let tags = vec!["cross-seed".to_owned()];
        let result = client
            .add_existing_with(
                "Movie.torrent",
                b"d4:infod4:name4:testee",
                OURS,
                &existing(
                    "unseenarr",
                    "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                    &tags,
                    ContentLayout::Original,
                    true,
                ),
                fast_poll(),
            )
            .await;
        let Err(QbError::Release(reason)) = result else {
            panic!("expected a release refusal, got {result:?}");
        };
        assert!(reason.contains("already in the category"), "{reason}");
        assert!(
            requests_to(&server, "/api/v2/torrents/add")
                .await
                .is_empty()
        );
        assert!(
            requests_to(&server, "/api/v2/torrents/recheck")
                .await
                .is_empty()
        );
        assert!(
            requests_to(&server, "/api/v2/torrents/resume")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_recheck_poll_ignores_the_stopped_state_before_checking() {
        let cases = [
            (
                VERSION_V4,
                PRECHECK_V4,
                RECHECK_V4,
                "/api/v2/torrents/resume",
            ),
            (
                VERSION_V5,
                PRECHECK_V5,
                RECHECK_V5,
                "/api/v2/torrents/start",
            ),
        ];
        for (version, precheck, done, start_path) in cases {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            version_answer(&server, version).await;
            categories_answer(&server, CATEGORIES).await;
            add_answer(&server).await;
            recheck_answer(&server).await;
            Mock::given(method("POST"))
                .and(path(start_path))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server)
                .await;
            info_responses(&server, &[EMPTY, precheck, precheck, CHECKING, done]).await;
            let tags = vec!["cross-seed".to_owned()];
            let poll = RecheckPoll {
                grace: Duration::from_secs(1),
                ..fast_poll()
            };
            let result = client
                .add_existing_with(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS,
                    &existing(
                        "unseenarr",
                        "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                        &tags,
                        ContentLayout::Original,
                        true,
                    ),
                    poll,
                )
                .await;
            assert_eq!(
                result,
                Ok(RecheckResult::Complete { started: true }),
                "{version}"
            );
            assert_eq!(requests_to(&server, start_path).await.len(), 1, "{version}");
        }
    }

    #[tokio::test]
    async fn the_major_version_is_read_on_every_add_existing_call() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        for version in [VERSION_V4, VERSION_V5] {
            Mock::given(method("GET"))
                .and(path("/api/v2/app/version"))
                .and(header("cookie", "SID=abc123"))
                .respond_with(ResponseTemplate::new(200).set_body_string(version))
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
        }
        categories_answer(&server, CATEGORIES).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/resume"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/start"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        info_responses(
            &server,
            &[
                EMPTY, RECHECK_V4, CHECKING, RECHECK_V4, EMPTY, RECHECK_V5, CHECKING, RECHECK_V5,
            ],
        )
        .await;
        let tags = vec!["cross-seed".to_owned()];
        for (version, expected_field, other_field) in [
            (VERSION_V4, "paused", "stopped"),
            (VERSION_V5, "stopped", "paused"),
        ] {
            let result = client
                .add_existing_with(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS,
                    &existing(
                        "unseenarr",
                        "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                        &tags,
                        ContentLayout::Original,
                        true,
                    ),
                    fast_poll(),
                )
                .await;
            assert_eq!(
                result,
                Ok(RecheckResult::Complete { started: true }),
                "{version}"
            );
            let added = requests_to(&server, "/api/v2/torrents/add").await;
            let last = added.last().unwrap();
            assert!(
                last.contains(&format!("name=\"{expected_field}\"")),
                "{version}"
            );
            assert!(
                !last.contains(&format!("name=\"{other_field}\"")),
                "{version}"
            );
        }
        assert_eq!(
            requests_to(&server, "/api/v2/torrents/resume").await.len(),
            1
        );
        assert_eq!(
            requests_to(&server, "/api/v2/torrents/start").await.len(),
            1
        );
    }

    #[tokio::test]
    async fn add_existing_refuses_an_invalid_info_hash_before_any_call() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        let tags = vec!["cross-seed".to_owned()];
        for hash in [
            "",
            " ",
            "abc",
            "8c212779b4abde7c6bc608063a0d008b7e40ce3",
            "8c212779b4abde7c6bc608063a0d008b7e40ce3g",
        ] {
            let result = client
                .add_existing_with(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    hash,
                    &existing(
                        "unseenarr",
                        "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                        &tags,
                        ContentLayout::Original,
                        true,
                    ),
                    fast_poll(),
                )
                .await;
            let Err(QbError::Unavailable(reason)) = result else {
                panic!("expected an unavailable error for {hash:?}");
            };
            assert!(reason.contains("info hash"), "{hash:?}: {reason}");
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_transient_listing_error_is_retried() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        version_answer(&server, VERSION_V4).await;
        categories_answer(&server, CATEGORIES).await;
        add_answer(&server).await;
        recheck_answer(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(500).set_body_string("busy"))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        info_responses(&server, &[RECHECK_V4, CHECKING, RECHECK_V4]).await;
        let tags = vec!["cross-seed".to_owned()];
        let result = client
            .add_existing_with(
                "Movie.torrent",
                b"d4:infod4:name4:testee",
                OURS,
                &existing(
                    "unseenarr",
                    "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                    &tags,
                    ContentLayout::Original,
                    false,
                ),
                fast_poll(),
            )
            .await;
        assert_eq!(result, Ok(RecheckResult::Complete { started: false }));
    }

    #[tokio::test]
    async fn repeated_listing_errors_are_bounded() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        version_answer(&server, VERSION_V4).await;
        categories_answer(&server, CATEGORIES).await;
        add_answer(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
            .mount(&server)
            .await;
        let tags = vec!["cross-seed".to_owned()];
        let result = client
            .add_existing_with(
                "Movie.torrent",
                b"d4:infod4:name4:testee",
                OURS,
                &existing(
                    "unseenarr",
                    "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                    &tags,
                    ContentLayout::Original,
                    false,
                ),
                fast_poll(),
            )
            .await;
        let Err(QbError::Unavailable(reason)) = result else {
            panic!("expected an unavailable error");
        };
        assert!(reason.contains("HTTP 503"), "{reason}");
    }

    #[test]
    fn only_paused_or_stopped_upload_with_finite_full_progress_is_complete() {
        for state in ["pausedUP", "stoppedUP"] {
            assert!(recheck_complete(&finished_torrent(state, 1.0)), "{state}");
            assert!(
                !recheck_complete(&finished_torrent(state, f64::NAN)),
                "{state} NaN"
            );
            assert!(
                !recheck_complete(&finished_torrent(state, 0.99)),
                "{state} 0.99"
            );
        }
        for state in [
            "error",
            "missingFiles",
            "allocating",
            "moving",
            "uploading",
            "stalledUP",
            "pausedDL",
            "stoppedDL",
            "checkingUP",
            "checkingDL",
        ] {
            let torrent = finished_torrent(state, 1.0);
            assert!(!recheck_complete(&torrent), "{state}");
        }
        assert!(!recheck_settled(&finished_torrent("checkingUP", 0.0)));
        assert!(!recheck_settled(&finished_torrent("moving", 1.0)));
        assert!(!recheck_settled(&finished_torrent("allocating", 1.0)));
        assert!(recheck_settled(&finished_torrent("error", 0.5)));
        assert!(recheck_settled(&finished_torrent("missingFiles", 0.5)));
    }

    #[tokio::test]
    async fn a_v5_error_state_is_reported_incomplete_and_never_started() {
        for state in ["error", "missingFiles"] {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            version_answer(&server, VERSION_V5).await;
            categories_answer(&server, CATEGORIES).await;
            add_answer(&server).await;
            recheck_answer(&server).await;
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/start"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            let terminal = torrent_json(state);
            info_responses(&server, &[EMPTY, RECHECK_V5, CHECKING, terminal.as_str()]).await;
            let tags = vec!["cross-seed".to_owned()];
            let result = client
                .add_existing_with(
                    "Movie.torrent",
                    b"d4:infod4:name4:testee",
                    OURS,
                    &existing(
                        "unseenarr",
                        "/downloads/Movie.2024.1080p.BluRay.x264-GRP",
                        &tags,
                        ContentLayout::Original,
                        true,
                    ),
                    fast_poll(),
                )
                .await;
            assert_eq!(
                result,
                Ok(RecheckResult::Incomplete { progress: 1.0 }),
                "{state}"
            );
            assert!(
                requests_to(&server, "/api/v2/torrents/start")
                    .await
                    .is_empty(),
                "{state}"
            );
        }
    }

    #[tokio::test]
    async fn set_share_limits_sends_the_goals_and_global_markers_for_unset_limits() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setShareLimits"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&server)
            .await;
        client
            .set_share_limits(
                &[OURS.to_owned()],
                ShareLimits {
                    ratio_limit: Some(1.5),
                    seeding_time_minutes: Some(120),
                },
            )
            .await
            .unwrap();
        client
            .set_share_limits(
                &[OURS.to_owned()],
                ShareLimits {
                    ratio_limit: None,
                    seeding_time_minutes: Some(30),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            requests_to(&server, "/api/v2/torrents/setShareLimits").await,
            [
                format!(
                    "hashes={OURS}&ratioLimit=1.5&seedingTimeLimit=120&inactiveSeedingTimeLimit=-2"
                ),
                format!(
                    "hashes={OURS}&ratioLimit=-2&seedingTimeLimit=30&inactiveSeedingTimeLimit=-2"
                ),
            ]
        );
    }

    #[tokio::test]
    async fn deleting_keeps_files_that_another_torrent_in_another_category_uses() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        let alone = "cccccccccccccccccccccccccccccccccccccccc";
        let ours = serde_json::json!([
            {
                "hash": OURS,
                "name": "Shared",
                "category": "unseenarr",
                "content_path": "/downloads/Shared/Shared.mkv",
            },
            {
                "hash": alone,
                "name": "Alone",
                "category": "unseenarr",
                "content_path": "/downloads/Alone/Alone.mkv",
            }
        ])
        .to_string();
        let all = serde_json::json!([
            {
                "hash": OURS,
                "name": "Shared",
                "category": "unseenarr",
                "content_path": "/downloads/Shared/Shared.mkv",
            },
            {
                "hash": OURS_TOO,
                "name": "HandAdded",
                "category": "manual-cross-seed",
                "content_path": "/downloads/Shared/Shared.mkv",
            },
            {
                "hash": alone,
                "name": "Alone",
                "category": "unseenarr",
                "content_path": "/downloads/Alone/Alone.mkv",
            }
        ])
        .to_string();
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ours))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param_is_missing("category"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(all))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&server)
            .await;
        let deleted = client
            .delete_keeping_shared_files("unseenarr", &[OURS.to_owned(), alone.to_owned()], |_| {
                true
            })
            .await
            .unwrap();
        assert_eq!(deleted.len(), 2);
        let bodies = requests_to(&server, "/api/v2/torrents/delete").await;
        assert!(
            bodies
                .iter()
                .any(|body| body.contains(&format!("hashes={alone}&deleteFiles=true"))),
            "{bodies:?}"
        );
        assert!(
            bodies
                .iter()
                .any(|body| body.contains(&format!("hashes={OURS}&deleteFiles=false"))),
            "{bodies:?}"
        );
        assert!(
            bodies.iter().all(|body| !body.contains("deleteFiles=true")
                || !body.contains(&format!("hashes={OURS}"))),
            "{bodies:?}"
        );
    }

    #[tokio::test]
    async fn deleting_deletes_no_files_when_the_full_listing_fails() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        let ours = serde_json::json!([{
            "hash": OURS,
            "name": "Alone",
            "category": "unseenarr",
            "content_path": "/downloads/Alone/Alone.mkv",
        }])
        .to_string();
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("category", "unseenarr"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ours))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param_is_missing("category"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let result = client
            .delete_keeping_shared_files("unseenarr", &[OURS.to_owned()], |_| true)
            .await;
        assert!(result.is_err(), "{result:?}");
        server.verify().await;
    }

    #[tokio::test]
    async fn settle_existing_waits_for_a_running_recheck_without_posting_again() {
        for (state, rechecks) in [
            ("checkingUP", 0),
            ("checkingDL", 0),
            ("checkingResumeData", 1),
        ] {
            let server = MockServer::start().await;
            let client = logged_in(&server).await;
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/recheck"))
                .respond_with(ResponseTemplate::new(200))
                .expect(rechecks)
                .mount(&server)
                .await;
            let checking = torrent_json(state);
            let complete = torrent_json("pausedUP");
            info_responses(&server, &[&checking, &checking, &complete]).await;
            let result = client
                .settle_existing_with("unseenarr", OURS, false, fast_poll())
                .await;
            assert_eq!(
                result,
                Ok(Some(RecheckResult::Complete { started: false })),
                "{state}"
            );
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn settle_existing_ignores_resume_data_before_the_real_recheck() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let resume = torrent_json("checkingResumeData");
        let incomplete = torrent_json("pausedDL");
        let checking = torrent_json("checkingUP");
        let complete = torrent_json("pausedUP");
        info_responses(
            &server,
            &[&resume, &incomplete, &checking, &checking, &complete],
        )
        .await;
        let result = client
            .settle_existing_with("unseenarr", OURS, false, fast_poll())
            .await;
        assert_eq!(result, Ok(Some(RecheckResult::Complete { started: false })));
        server.verify().await;
    }

    #[tokio::test]
    async fn add_existing_stopped_uploads_without_recheck_or_start() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        version_answer(&server, VERSION_V5).await;
        categories_answer(&server, CATEGORIES).await;
        add_answer(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/recheck"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/start"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        info_responses(&server, &[EMPTY, RECHECK_V5]).await;
        let tags = vec!["cross-seed".to_owned()];
        let hash = client
            .add_existing_stopped(
                "Movie.torrent",
                b"d4:infod4:name4:testee",
                OURS,
                &existing(
                    "unseenarr",
                    "/downloads/Movie",
                    &tags,
                    ContentLayout::NoSubfolder,
                    true,
                ),
            )
            .await
            .unwrap();
        assert_eq!(hash, OURS);
        server.verify().await;
    }

    #[tokio::test]
    async fn deleting_a_torrent_the_caller_keeps_protects_its_shared_files() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        let info = serde_json::json!([
            {
                "hash": OURS,
                "name": "ToDelete",
                "category": "unseenarr",
                "content_path": "/downloads/Shared/Shared.mkv",
            },
            {
                "hash": OURS_TOO,
                "name": "Kept",
                "category": "unseenarr",
                "content_path": "/downloads/Shared/Shared.mkv",
            }
        ])
        .to_string();
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(header("cookie", "SID=abc123"))
            .respond_with(ResponseTemplate::new(200).set_body_string(info))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .and(body_string_contains("deleteFiles=false"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        client
            .delete_keeping_shared_files("unseenarr", &[OURS.to_owned()], |_| true)
            .await
            .unwrap();
        server.verify().await;
    }
}
