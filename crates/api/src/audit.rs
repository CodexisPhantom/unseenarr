//! The audit log: recording helper, sign-in events and the read route
//! (docs/11-security.md, "Audit log").
//!
//! `data` holds changed field names with old and new values. A secret is
//! never written, only the fact that it changed.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, FromRequestParts, Query, Request, State};
use axum::http::header::SET_COOKIE;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::Response;
use chrono::{DateTime, SecondsFormat, Utc};
use db::audit::{Filter, NewEntry};
use ipnet::{IpNet, Ipv4Net};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Caller, Require, SystemAudit};
use crate::error::Problem;

const DEFAULT_PAGE_SIZE: u64 = 50;
const MAX_PAGE_SIZE: u64 = 500;
/// Sign-in bodies are small; a larger one is not read.
const BODY_LIMIT: usize = 64 * 1024;

/// Parses `UNSEENARR_TRUSTED_PROXIES`: comma-separated CIDRs whose own
/// `X-Forwarded-For` chains are trusted. A bare IP address is a single host.
/// `None` and empty entries trust nothing.
pub fn parse_trusted_proxies(value: Option<&str>) -> Result<Arc<[IpNet]>, String> {
    let mut proxies = Vec::new();
    let Some(value) = value else {
        return Ok(Arc::from(proxies));
    };
    for entry in value.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let net = match entry.parse::<IpNet>() {
            Ok(net) => net,
            Err(error) => entry
                .parse::<IpAddr>()
                .map(IpNet::from)
                .map_err(|_| format!("invalid trusted proxy {entry:?}: {error}"))?,
        };
        proxies.push(normalize_net(net));
    }
    Ok(Arc::from(proxies))
}

/// An IPv4-mapped IPv6 address (`::ffff:10.0.0.1`, as a dual-stack socket
/// reports it) is the IPv4 address.
fn normalize_ip(ip: IpAddr) -> IpAddr {
    if let IpAddr::V6(ip) = ip
        && let Some(ip) = ip.to_ipv4_mapped()
    {
        IpAddr::V4(ip)
    } else {
        ip
    }
}

/// The IPv4 form of an IPv4-mapped network, so it matches normalized peers.
fn normalize_net(net: IpNet) -> IpNet {
    match net {
        IpNet::V6(net) => {
            if net.prefix_len() >= 96
                && let Some(ip) = net.addr().to_ipv4_mapped()
                && let Ok(net) = Ipv4Net::new(ip, net.prefix_len() - 96)
            {
                return IpNet::V4(net);
            }
            IpNet::V6(net)
        }
        net => net,
    }
}

fn is_trusted(ip: IpAddr, trusted: &[IpNet]) -> bool {
    trusted.iter().any(|net| net.contains(&ip))
}

/// Whether the peer of `parts` is an address in `trusted`. Requests without
/// socket information (router tests) are never trusted.
pub(crate) fn peer_is_trusted(parts: &Parts, trusted: &[IpNet]) -> bool {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(address)| is_trusted(normalize_ip(address.ip()), trusted))
}

/// The client address: the peer, unless the peer is a trusted proxy, in
/// which case the rightmost untrusted `X-Forwarded-For` entry. Entries left
/// of that one are not read: anyone before the first untrusted hop could
/// have written them. An entry that does not parse stops the walk at the
/// last trusted hop. When every entry is trusted, the leftmost one is the
/// client.
pub(crate) fn resolve_client_ip(
    peer: Option<IpAddr>,
    forwarded_for: &[&str],
    trusted: &[IpNet],
) -> Option<IpAddr> {
    let mut current = normalize_ip(peer?);
    for entry in forwarded_for.iter().rev() {
        if !is_trusted(current, trusted) {
            break;
        }
        match entry.trim().parse::<IpAddr>() {
            Ok(ip) => current = normalize_ip(ip),
            Err(_) => break,
        }
    }
    Some(current)
}

/// The address of the client that sent the request: the peer, or the
/// rightmost untrusted `X-Forwarded-For` entry behind a trusted proxy
/// (`UNSEENARR_TRUSTED_PROXIES`). `None` in tests that call the router
/// without a socket.
#[derive(Debug, Clone, Default)]
pub struct ClientIp(Option<String>);

impl ClientIp {
    /// The resolved address as text, when the request had one.
    pub(crate) fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(address)| address.ip());
        let forwarded: Vec<String> = parts
            .headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(|value| value.to_owned())
            .collect();
        let entries: Vec<&str> = forwarded
            .iter()
            .flat_map(|value| value.split(','))
            .collect();
        Ok(Self(
            resolve_client_ip(peer, &entries, &state.trusted_proxies).map(|ip| ip.to_string()),
        ))
    }
}

/// Who acted.
#[derive(Debug, Clone)]
pub struct Actor {
    user_id: Option<String>,
    name: String,
    api_key: Option<i32>,
    agent: Option<String>,
}

impl Actor {
    /// The user behind a request. The name is read now, so the row keeps it
    /// after the user is renamed or deleted. When the user row is already
    /// gone, the row keeps the id as the name and stores no actor id, so the
    /// foreign key does not reject it.
    pub async fn of(state: &AppState, caller: &Caller) -> Self {
        match db::users::find(&state.db, caller.user_id()).await {
            Ok(Some(detail)) => Self {
                user_id: Some(caller.user_id().to_owned()),
                name: detail.user.name,
                api_key: caller.api_key(),
                agent: caller.agent().map(str::to_owned),
            },
            _ => Self {
                user_id: None,
                name: caller.user_id().to_owned(),
                api_key: None,
                agent: caller.agent().map(str::to_owned),
            },
        }
    }

    /// Like [`Actor::of`], with a name captured earlier. When the user row is
    /// gone the name is kept, `user_id` is `None` and so is `api_key` because
    /// its row went with the user.
    pub async fn named(state: &AppState, caller: &Caller, name: &str) -> Self {
        let user_exists = matches!(
            db::users::find(&state.db, caller.user_id()).await,
            Ok(Some(_))
        );
        Self {
            user_id: if user_exists {
                Some(caller.user_id().to_owned())
            } else {
                None
            },
            name: name.to_owned(),
            api_key: if user_exists { caller.api_key() } else { None },
            agent: caller.agent().map(str::to_owned),
        }
    }

    pub fn user(id: &str, name: &str) -> Self {
        Self {
            user_id: Some(id.to_owned()),
            name: name.to_owned(),
            api_key: None,
            agent: None,
        }
    }

    /// Somebody who is not a known user, for example a failed sign-in.
    pub fn unknown(name: &str) -> Self {
        Self {
            user_id: None,
            name: name.to_owned(),
            api_key: None,
            agent: None,
        }
    }

    /// The actor an event row records: `agent:` for an agent action, else
    /// the user id, or the recorded name for a non-user actor.
    pub fn event_actor(&self) -> String {
        match &self.agent {
            Some(agent) => format!("agent:{agent}"),
            None => self.user_id.clone().unwrap_or_else(|| self.name.clone()),
        }
    }
}

/// One thing that happened.
#[derive(Debug)]
pub struct Event {
    action: &'static str,
    target: Option<(&'static str, String)>,
    data: Option<Value>,
}

impl Event {
    pub fn new(action: &'static str) -> Self {
        Self {
            action,
            target: None,
            data: None,
        }
    }

    pub fn target(mut self, kind: &'static str, id: impl ToString) -> Self {
        self.target = Some((kind, id.to_string()));
        self
    }

    pub fn data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Collects the fields that differ, as `{ field: { old, new } }`.
#[derive(Debug, Default)]
pub struct Changes(Map<String, Value>);

impl Changes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the field when `old` and `new` differ.
    pub fn field(mut self, name: &str, old: impl Serialize, new: impl Serialize) -> Self {
        let (old, new) = (json!(old), json!(new));
        if old != new {
            self.0
                .insert(name.into(), json!({ "old": old, "new": new }));
        }
        self
    }

    /// A secret that changed: the fact, not the value.
    pub fn secret(mut self, name: &str) -> Self {
        self.0.insert(name.into(), json!("changed"));
        self
    }

    pub fn into_data(self) -> Value {
        Value::Object(self.0)
    }
}

/// Writes one row. A failure is logged and does not undo the action that
/// already happened.
pub async fn record(state: &AppState, actor: &Actor, ip: &ClientIp, event: Event) {
    let (target_kind, target_id) = match event.target {
        Some((kind, id)) => (Some(kind.to_owned()), Some(id)),
        None => (None, None),
    };
    let entry = NewEntry {
        actor_user_id: actor.user_id.clone(),
        actor_name: actor.name.clone(),
        api_key_id: actor.api_key,
        action: event.action.to_owned(),
        target_kind,
        target_id,
        data: event.data,
        ip_address: ip.0.clone(),
    };
    if let Err(error) = db::audit::record(&state.db, entry).await {
        tracing::error!(%error, action = event.action, "audit log write failed");
    }
}

/// How a sign-in attempt reached the auth library.
///
/// The two-factor methods can finish a sign-in started with a password,
/// and `verify-totp` also confirms TOTP enrolment for a user who is
/// already signed in. That second use is not a sign-in, so the audit hook
/// resolves the caller before those requests and records nothing when one
/// was already signed in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignInMethod {
    Password,
    Passkey,
    Totp,
    BackupCode,
    Otp,
}

impl SignInMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Passkey => "passkey",
            Self::Totp => "totp",
            Self::BackupCode => "backup_code",
            Self::Otp => "otp",
        }
    }

    fn completes_two_factor_challenge(self) -> bool {
        matches!(self, Self::Totp | Self::BackupCode | Self::Otp)
    }

    /// The actor name on a failed attempt whose user is not known.
    fn unknown_actor(self) -> &'static str {
        match self {
            Self::Passkey => "passkey",
            Self::Totp | Self::BackupCode | Self::Otp => "two-factor",
            Self::Password => "",
        }
    }
}

/// Records what the library's own routes do: sign-in, failed sign-in and
/// sign-out. Layered on the auth router only.
pub async fn auth_events(
    State(state): State<AppState>,
    ip: ClientIp,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().trim_end_matches('/').to_owned();
    if path.ends_with("/sign-in/email") {
        sign_in_attempt(&state, &ip, request, next, SignInMethod::Password).await
    } else if path.ends_with("/passkey/verify-authentication") {
        sign_in_attempt(&state, &ip, request, next, SignInMethod::Passkey).await
    } else if path.ends_with("/two-factor/verify-totp") {
        sign_in_attempt(&state, &ip, request, next, SignInMethod::Totp).await
    } else if path.ends_with("/two-factor/verify-backup-code") {
        sign_in_attempt(&state, &ip, request, next, SignInMethod::BackupCode).await
    } else if path.ends_with("/two-factor/verify-otp") {
        sign_in_attempt(&state, &ip, request, next, SignInMethod::Otp).await
    } else if path.ends_with("/sign-out") {
        sign_out(&state, &ip, request, next).await
    } else {
        next.run(request).await
    }
}

/// Records one sign-in attempt: `auth.sign_in` only when the attempt
/// established a session, and `auth.sign_in_failed` on a client error.
///
/// A password sign-in that stops at the two-factor challenge returns 200
/// with `twoFactorRedirect` and no session. Nothing is recorded for it:
/// the later verify request records the sign-in when it establishes the
/// session, or a failed sign-in when the code is wrong. Only the password
/// request body is read, for the email a failure names. Verification
/// codes and passkey assertions are never read here, so they cannot reach
/// the log.
async fn sign_in_attempt(
    state: &AppState,
    ip: &ClientIp,
    request: Request,
    next: Next,
    method: SignInMethod,
) -> Response {
    let (mut parts, body) = request.into_parts();
    // A two-factor verify for an already signed-in user confirms enrolment
    // instead of finishing a sign-in. Resolved before the handler runs,
    // like sign-out resolves its actor.
    let already_signed_in = method.completes_two_factor_challenge()
        && Caller::from_request_parts(&mut parts, state).await.is_ok();
    let (email, body) = if method == SignInMethod::Password {
        let Ok(bytes) = to_bytes(body, BODY_LIMIT).await else {
            return next.run(Request::from_parts(parts, Body::empty())).await;
        };
        let email = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|body| body["email"].as_str().map(str::to_owned))
            .unwrap_or_default();
        (email, Body::from(bytes))
    } else {
        (String::new(), body)
    };
    let response = next.run(Request::from_parts(parts, body)).await;

    let status = response.status();
    if status.is_success() {
        let (parts, body) = response.into_parts();
        let set_cookies: Vec<String> = parts
            .headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::to_owned))
            .collect();
        let bytes = to_bytes(body, BODY_LIMIT).await.unwrap_or_default();
        let reply: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if !already_signed_in && let Some((id, name)) = established_sign_in(&reply, &set_cookies) {
            let event = Event::new("auth.sign_in")
                .target("user", &id)
                .data(json!({ "method": method.as_str() }));
            record(state, &Actor::user(&id, &name), ip, event).await;
        }
        return Response::from_parts(parts, Body::from(bytes));
    }
    if status.is_client_error() && !already_signed_in {
        let (actor, data) = if method == SignInMethod::Password {
            (
                Actor::unknown(&email),
                json!({ "email": email, "method": method.as_str() }),
            )
        } else {
            (
                Actor::unknown(method.unknown_actor()),
                json!({ "method": method.as_str() }),
            )
        };
        let event = Event::new("auth.sign_in_failed").data(data);
        record(state, &actor, ip, event).await;
    }
    response
}

/// The user a successful reply signed in, when the reply actually
/// established a session.
///
/// A reply that stops at the two-factor challenge names no user and sets
/// only a clearing session cookie, so both checks reject it. A session
/// behind the `__Secure-` prefix counts, as the library sets that name on
/// https origins.
fn established_sign_in(reply: &Value, set_cookies: &[String]) -> Option<(String, String)> {
    if reply["twoFactorRedirect"].as_bool() == Some(true) {
        return None;
    }
    let id = reply["user"]["id"].as_str().filter(|id| !id.is_empty())?;
    if !set_cookies
        .iter()
        .any(|cookie| is_live_session_cookie(cookie))
    {
        return None;
    }
    let name = reply["user"]["name"].as_str().unwrap_or(id);
    Some((id.to_owned(), name.to_owned()))
}

/// A `Set-Cookie` value that sets a session token, as opposed to the
/// clearing cookie a stopped sign-in sends back.
fn is_live_session_cookie(set_cookie: &str) -> bool {
    let mut attributes = set_cookie.split(';');
    let Some(pair) = attributes.next() else {
        return false;
    };
    let Some((name, value)) = pair.split_once('=') else {
        return false;
    };
    if !name.trim().ends_with("session_token") || value.trim().is_empty() {
        return false;
    }
    !attributes.any(|attribute| attribute.trim().eq_ignore_ascii_case("Max-Age=0"))
}

async fn sign_out(state: &AppState, ip: &ClientIp, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    // Resolved before the session is deleted.
    let actor = match Caller::from_request_parts(&mut parts, state).await {
        Ok(caller) => Some(Actor::of(state, &caller).await),
        Err(_) => None,
    };
    let response = next.run(Request::from_parts(parts, body)).await;
    if let (Some(actor), true) = (actor, response.status().is_success()) {
        record(state, &actor, ip, Event::new("auth.sign_out")).await;
    }
    response
}

/// Query of `GET /api/v1/audit-log`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct AuditParams {
    /// User id of the actor.
    actor: Option<String>,
    /// For example `role.updated`.
    action: Option<String>,
    target_kind: Option<String>,
    target_id: Option<String>,
    /// RFC 3339. Rows at or after this time.
    from: Option<String>,
    /// RFC 3339. Rows before this time.
    to: Option<String>,
    /// Starts at 1.
    page: Option<u64>,
    /// 1 to 500. Default 50.
    page_size: Option<u64>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    id: i32,
    created_at: String,
    /// Empty after the actor is deleted; `actorName` still names them.
    actor_user_id: Option<String>,
    actor_name: String,
    api_key_id: Option<i32>,
    /// For example `role.updated`.
    action: String,
    target_kind: Option<String>,
    target_id: Option<String>,
    /// Changed fields with old and new values. Never a secret value.
    #[schema(value_type = Option<Object>)]
    data: Option<Value>,
    ip_address: Option<String>,
}

impl From<db::entities::audit_log::Model> for AuditEntry {
    fn from(row: db::entities::audit_log::Model) -> Self {
        Self {
            id: row.id,
            created_at: row.created_at,
            actor_user_id: row.actor_user_id,
            actor_name: row.actor_name,
            api_key_id: row.api_key_id,
            action: row.action,
            target_kind: row.target_kind,
            target_id: row.target_id,
            data: row.data,
            ip_address: row.ip_address,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditPage {
    items: Vec<AuditEntry>,
    page: u64,
    page_size: u64,
    total: u64,
}

/// A time in the format the table stores, so that text comparison orders it.
fn stored_time(field: &str, text: Option<&str>) -> Result<Option<String>, Problem> {
    text.map(|text| {
        DateTime::parse_from_rfc3339(text)
            .map(|time| {
                time.with_timezone(&Utc)
                    .to_rfc3339_opts(SecondsFormat::Millis, true)
            })
            .map_err(|_| Problem::validation(field, "must be an RFC 3339 time"))
    })
    .transpose()
}

/// The audit log, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/audit-log",
    operation_id = "list_audit_log",
    tag = "system",
    params(AuditParams),
    responses(
        (status = 200, description = "One page of rows", body = AuditPage),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list(
    _: Require<SystemAudit>,
    State(state): State<AppState>,
    Query(params): Query<AuditParams>,
) -> Result<Json<AuditPage>, Problem> {
    let page = params.page.unwrap_or(1);
    let page_size = params.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if page == 0 {
        return Err(Problem::validation("page", "starts at 1"));
    }
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err(Problem::validation("pageSize", "must be 1 to 500"));
    }
    let filter = Filter {
        actor_user_id: params.actor,
        action: params.action,
        target_kind: params.target_kind,
        target_id: params.target_id,
        from: stored_time("from", params.from.as_deref())?,
        to: stored_time("to", params.to.as_deref())?,
    };
    let (rows, total) = db::audit::list(&state.db, &filter, page, page_size)
        .await
        .map_err(|error| {
            tracing::error!(%error, "audit log");
            Problem::internal()
        })?;
    Ok(Json(AuditPage {
        items: rows.into_iter().map(AuditEntry::from).collect(),
        page,
        page_size,
        total,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn trusted(text: &str) -> Arc<[IpNet]> {
        parse_trusted_proxies(Some(text)).unwrap()
    }

    #[test]
    fn trusted_proxies_are_empty_when_unset_or_blank() {
        assert!(parse_trusted_proxies(None).unwrap().is_empty());
        assert!(parse_trusted_proxies(Some("")).unwrap().is_empty());
        assert!(parse_trusted_proxies(Some(" , ")).unwrap().is_empty());
    }

    #[test]
    fn trusted_proxies_parse_cidrs_and_bare_addresses() {
        let proxies = trusted("10.0.0.0/8, 192.0.2.1 ,2001:db8::/32");
        assert_eq!(proxies.len(), 3);
        assert!(is_trusted(addr("10.1.2.3"), &proxies));
        assert!(is_trusted(addr("192.0.2.1"), &proxies));
        assert!(!is_trusted(addr("192.0.2.2"), &proxies));
        assert!(is_trusted(addr("2001:db8::1"), &proxies));
    }

    #[test]
    fn an_invalid_trusted_proxy_is_named_in_the_error() {
        let error = parse_trusted_proxies(Some("10.0.0.0/8, nowhere")).unwrap_err();
        assert!(error.contains("\"nowhere\""), "{error}");
    }

    #[test]
    fn without_trusted_proxies_the_peer_is_the_client() {
        let none: Arc<[IpNet]> = Arc::from([]);
        assert_eq!(resolve_client_ip(None, &["203.0.113.7"], &none), None);
        assert_eq!(
            resolve_client_ip(Some(addr("192.0.2.9")), &["203.0.113.7"], &none),
            Some(addr("192.0.2.9"))
        );
        // An untrusted peer cannot spoof the header either.
        assert_eq!(
            resolve_client_ip(
                Some(addr("192.0.2.9")),
                &["203.0.113.7"],
                &trusted("10.0.0.0/8"),
            ),
            Some(addr("192.0.2.9"))
        );
    }

    #[test]
    fn behind_a_trusted_proxy_the_rightmost_untrusted_entry_is_the_client() {
        let proxies = trusted("10.0.0.0/8");
        // Entries left of the first untrusted hop may be spoofed.
        assert_eq!(
            resolve_client_ip(
                Some(addr("10.0.0.2")),
                &["198.51.100.1", "203.0.113.7", "10.0.0.1"],
                &proxies,
            ),
            Some(addr("203.0.113.7"))
        );
        // No forwarded chain: the proxy itself is what we have.
        assert_eq!(
            resolve_client_ip(Some(addr("10.0.0.2")), &[], &proxies),
            Some(addr("10.0.0.2"))
        );
        // A chain of trusted hops only: the leftmost is the client.
        assert_eq!(
            resolve_client_ip(Some(addr("10.0.0.2")), &["10.0.0.5"], &proxies),
            Some(addr("10.0.0.5"))
        );
        assert_eq!(
            resolve_client_ip(
                Some(addr("2001:db8::2")),
                &["2001:db8:1::1"],
                &trusted("2001:db8::/32"),
            ),
            Some(addr("2001:db8:1::1"))
        );
    }

    #[test]
    fn an_unparseable_forwarded_entry_stops_the_walk() {
        let proxies = trusted("10.0.0.0/8");
        assert_eq!(
            resolve_client_ip(
                Some(addr("10.0.0.2")),
                &["203.0.113.7", "garbage"],
                &proxies,
            ),
            Some(addr("10.0.0.2"))
        );
        // Garbage left of an already found untrusted client is not read.
        assert_eq!(
            resolve_client_ip(
                Some(addr("10.0.0.2")),
                &["garbage", "203.0.113.7"],
                &proxies,
            ),
            Some(addr("203.0.113.7"))
        );
    }

    #[test]
    fn ipv4_mapped_peers_match_ipv4_trusted_networks() {
        assert_eq!(
            resolve_client_ip(
                Some(addr("::ffff:10.0.0.2")),
                &["203.0.113.7"],
                &trusted("10.0.0.0/8"),
            ),
            Some(addr("203.0.113.7"))
        );
        assert_eq!(
            resolve_client_ip(
                Some(addr("::ffff:10.0.0.2")),
                &["::ffff:203.0.113.7"],
                &trusted("::ffff:10.0.0.0/120"),
            ),
            Some(addr("203.0.113.7"))
        );
    }

    fn cookies(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    const LIVE_COOKIE: &str =
        "better-auth.session_token=token.signature; Max-Age=2592000; Path=/; HttpOnly";

    #[test]
    fn a_reply_with_a_user_and_a_live_session_cookie_established_a_sign_in() {
        // The password, two-factor verify and passkey replies all carry
        // the user this way. The passkey reply also carries its session.
        for reply in [
            json!({ "token": "t", "user": { "id": "u1", "name": "Owner" } }),
            json!({ "session": { "userId": "u1" }, "user": { "id": "u1", "name": "Owner" } }),
        ] {
            assert_eq!(
                established_sign_in(&reply, &cookies(&[LIVE_COOKIE])),
                Some(("u1".to_owned(), "Owner".to_owned()))
            );
        }
    }

    #[test]
    fn a_reply_without_a_name_falls_back_to_the_user_id() {
        let reply = json!({ "user": { "id": "u1" } });
        assert_eq!(
            established_sign_in(&reply, &cookies(&[LIVE_COOKIE])),
            Some(("u1".to_owned(), "u1".to_owned()))
        );
    }

    #[test]
    fn the_two_factor_challenge_reply_established_no_sign_in() {
        // What a password sign-in with TOTP enrolled returns: no user,
        // a clearing session cookie and the two-factor cookie.
        let reply = json!({ "twoFactorRedirect": true, "twoFactorMethods": ["totp"] });
        let clearing = cookies(&[
            "better-auth.session_token=; Max-Age=0; Path=/; HttpOnly",
            "better-auth.two_factor=2fa-id.signature; Max-Age=600; Path=/; HttpOnly",
        ]);
        assert_eq!(established_sign_in(&reply, &clearing), None);
        // The redirect flag alone rejects a reply, even a synthetic one
        // that also names a user and sets a live cookie.
        let reply = json!({
            "twoFactorRedirect": true,
            "user": { "id": "u1", "name": "Owner" },
        });
        assert_eq!(established_sign_in(&reply, &cookies(&[LIVE_COOKIE])), None);
    }

    #[test]
    fn a_user_without_a_live_session_cookie_established_no_sign_in() {
        let reply = json!({ "user": { "id": "u1", "name": "Owner" } });
        // No cookie at all, and only the clearing cookie the challenge
        // reply sends, both fall short of a session.
        assert_eq!(established_sign_in(&reply, &[]), None);
        assert_eq!(
            established_sign_in(
                &reply,
                &cookies(&["better-auth.session_token=; Max-Age=0; Path=/"]),
            ),
            None
        );
        // An empty user id names nobody.
        let reply = json!({ "user": { "id": "", "name": "Owner" } });
        assert_eq!(established_sign_in(&reply, &cookies(&[LIVE_COOKIE])), None);
    }

    #[test]
    fn a_secure_prefixed_session_cookie_is_live() {
        let reply = json!({ "user": { "id": "u1", "name": "Owner" } });
        let secure = "__Secure-better-auth.session_token=token.signature; Max-Age=2592000";
        assert!(established_sign_in(&reply, &cookies(&[secure])).is_some());
        // Session data and the two-factor cookie are not the session.
        for other in [
            "better-auth.session_data=data; Max-Age=2592000",
            "better-auth.two_factor=2fa-id.signature; Max-Age=600",
        ] {
            assert!(!is_live_session_cookie(other), "{other}");
            assert_eq!(established_sign_in(&reply, &cookies(&[other])), None);
        }
    }

    #[test]
    fn event_actor_marks_agents_and_falls_back_to_the_user_or_name() {
        assert_eq!(Actor::user("user-1", "Ada").event_actor(), "user-1");
        assert_eq!(Actor::unknown("system").event_actor(), "system");
        let agent = Actor {
            agent: Some("assistant".to_owned()),
            ..Actor::user("user-1", "Ada")
        };
        assert_eq!(agent.event_actor(), "agent:assistant");
    }

    #[tokio::test]
    async fn a_deleted_user_clears_the_api_key_from_both_actor_constructors() {
        use unseenarr_core::permission::EffectivePermissions;

        let (db, _dir) = db::testing::temp_db().await;
        db::testing::insert_user(&db, "u1").await;
        let key = db::api_keys::create(
            &db,
            "u1",
            "Key",
            "hash",
            "prefix",
            &std::collections::BTreeSet::new(),
        )
        .await
        .unwrap();
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let caller = Caller::new(
            "u1",
            EffectivePermissions::new(true, Vec::<&str>::new()),
            Some(key.id),
            None,
        );
        db::users::delete(&state.db, "u1").await.unwrap();

        let named = Actor::named(&state, &caller, "Ada").await;
        assert_eq!(named.user_id, None);
        assert_eq!(named.name, "Ada");
        assert_eq!(named.api_key, None);

        let of = Actor::of(&state, &caller).await;
        assert_eq!(of.user_id, None);
        assert_eq!(of.name, "u1");
        assert_eq!(of.api_key, None);
    }
}
