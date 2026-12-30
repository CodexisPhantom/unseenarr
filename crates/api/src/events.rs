//! Server-sent events (`GET /api/v1/events`) with permission filtering at send
//! time (docs/05-api.md, "SSE").

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::stream::{self, Stream};
use serde_json::Value;
use tokio::sync::broadcast;
use unseenarr_core::permission::Permission;

use crate::AppState;
use crate::access::Caller;
use crate::auth::Policy;
use crate::error::Problem;
use crate::shutdown::ShutdownToken;
use crate::stream_access::LiveAccess;

/// One event published on the bus. `permission` is checked against the
/// recipient's live grants when the event is sent; `library_id` additionally
/// restricts delivery to recipients who hold `permission` in that library;
/// `target_user` limits an event to one user. With
/// `target_user_or_permission` the two are alternatives instead: the named
/// user receives the event without the permission, as do its holders (the
/// `request.updated` audience: the requester, and approvers of the library).
#[derive(Debug, Clone)]
pub struct AppEvent {
    pub kind: String,
    pub data: Value,
    pub permission: Option<Permission>,
    pub library_id: Option<i32>,
    pub target_user: Option<String>,
    pub target_user_or_permission: bool,
    pub target_api_key: Option<i32>,
}

/// Broadcast bus shared by every connected SSE client.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<AppEvent>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    /// The channel holds 256 events; a client that falls further behind
    /// resynchronizes its permissions and continues with new events.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { tx }
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.tx.subscribe()
    }

    /// Sends `event` to every listener. A no-op when nobody is connected.
    pub fn publish(&self, event: AppEvent) {
        let _ = self.tx.send(event);
    }
}

/// Actor of an event caused by the system rather than a person.
pub const SYSTEM_ACTOR: &str = "system";

/// The actor an event row records for a caller: `agent:<name>` for an agent
/// action, else the user id.
#[must_use]
pub fn actor_of(caller: &Caller) -> String {
    match caller.agent() {
        Some(agent) => format!("agent:{agent}"),
        None => caller.user_id().to_owned(),
    }
}

/// The notification event name a domain event maps to, if any.
fn notification_event(kind: &str) -> Option<&'static str> {
    match kind {
        "release.grabbed" => Some("grabbed"),
        "import.completed" => Some("imported"),
        "download.failed" | "import.failed" => Some("failed"),
        "movie.requested" => Some("request_created"),
        "show.requested" => Some("request_created"),
        _ => None,
    }
}

/// Stores a domain event and queues the notifications it maps to. Never
/// fails the caller: a storage error is logged and notifications still go out.
pub async fn emit(
    state: &AppState,
    kind: &str,
    payload: Value,
    actor: &str,
    dedupe_key: Option<&str>,
) {
    let notify =
        match db::events::emit_new(&state.db, kind, payload.clone(), actor, dedupe_key).await {
            Ok(emitted) => {
                if emitted.inserted && !emitted.event.actor.starts_with("agent:") {
                    crate::ai_rules::on_event(state, &emitted.event).await;
                }
                emitted.inserted
            }
            Err(error) => {
                tracing::warn!(%error, kind, "could not store a domain event");
                true
            }
        };
    if notify && let Some(event) = notification_event(kind) {
        crate::notifications::notify(state, event, payload).await;
    }
}

struct FilterState {
    /// Ends the stream when shutdown begins, so graceful HTTP shutdown is
    /// not held open by idle SSE connections (issue #374).
    shutdown: ShutdownToken,
    rx: broadcast::Receiver<AppEvent>,
    access: LiveAccess,
}

/// A stream of events the caller may see. Permissions are loaded lazily and
/// refreshed after a lag or a `permissions.changed` event, so a revoked
/// permission stops delivery on an already open connection. The stream
/// never ends on shutdown; use [`filtered_with_shutdown`] for that.
pub fn filtered(
    bus: &EventBus,
    db: db::DatabaseConnection,
    policy: Policy,
    user_id: String,
    api_key: Option<i32>,
    session_id: Option<String>,
) -> impl Stream<Item = Result<Event, Infallible>> + use<> {
    filtered_with_shutdown(
        bus,
        db,
        policy,
        user_id,
        api_key,
        session_id,
        ShutdownToken::new(),
    )
}

/// Like [`filtered`], but the stream also ends as soon as `shutdown` is
/// cancelled. A client that reconnects after a server restart starts with
/// new events only, as it already does after any dropped stream.
pub fn filtered_with_shutdown(
    bus: &EventBus,
    db: db::DatabaseConnection,
    policy: Policy,
    user_id: String,
    api_key: Option<i32>,
    session_id: Option<String>,
    shutdown: ShutdownToken,
) -> impl Stream<Item = Result<Event, Infallible>> + use<> {
    let state = FilterState {
        shutdown,
        rx: bus.subscribe(),
        access: LiveAccess::new(db, policy, user_id, api_key, session_id),
    };
    stream::unfold(state, |mut state| async move {
        loop {
            if state.shutdown.is_cancelled() {
                return None;
            }
            let received = tokio::select! {
                _ = state.shutdown.cancelled() => return None,
                _ = tokio::time::sleep_until(state.access.next_revocation_check()),
                    if state.access.has_credential() => {
                    if state.access.revoked().await {
                        return None;
                    }
                    continue;
                }
                received = state.rx.recv() => received,
            };
            match received {
                Ok(event) => {
                    if state.access.revoked().await {
                        return None;
                    }
                    if event.kind == "permissions.changed" && !state.access.refresh().await {
                        return None;
                    }
                    if let Some(target_key) = event.target_api_key {
                        if Some(target_key) == state.access.api_key() {
                            return None;
                        }
                        continue;
                    }
                    let is_target = event
                        .target_user
                        .as_deref()
                        .is_some_and(|target| target == state.access.user_id());
                    if !event.target_user_or_permission
                        && let Some(target) = &event.target_user
                        && target != state.access.user_id()
                    {
                        continue;
                    }
                    if let Some(permission) = event.permission {
                        if state.access.permissions().is_none() && !state.access.refresh().await {
                            return None;
                        }
                        let Some(permissions) = state.access.permissions() else {
                            continue;
                        };
                        let mut allowed = match event.library_id {
                            Some(library_id) => {
                                permissions.allows_in_library(permission, library_id)
                            }
                            None => permissions.has(permission),
                        };
                        if allowed
                            && let Some(key) = state.access.key_permissions().await
                            && !key.contains(permission.as_str())
                        {
                            allowed = false;
                        }
                        // The named user still receives an either/or event
                        // without the permission (and an API key narrowed
                        // away from it); everyone else needs the permission.
                        if !allowed && !(event.target_user_or_permission && is_target) {
                            continue;
                        }
                    } else if event.target_user_or_permission
                        && event.target_user.is_some()
                        && !is_target
                    {
                        continue;
                    }
                    match Event::default()
                        .event(event.kind.as_str())
                        .json_data(event.data)
                    {
                        Ok(sse) => return Some((Ok(sse), state)),
                        Err(error) => {
                            tracing::error!(%error, kind = %event.kind, "failed to encode SSE event");
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        user = %state.access.user_id(),
                        skipped,
                        "SSE client lagged behind event bus"
                    );
                    if !state.access.refresh().await {
                        return None;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
}

/// `GET /api/v1/events`: the caller's permission-filtered event stream.
#[utoipa::path(
    get,
    path = "/api/v1/events",
    tag = "events",
    responses(
        (
            status = 200,
            description = "Server-sent event stream",
            content_type = "text/event-stream",
            body = String,
        ),
        (status = 401, description = "Not signed in", body = Problem),
    )
)]
pub async fn stream_events(
    State(state): State<AppState>,
    caller: Caller,
) -> axum::response::Response {
    let stream = filtered_with_shutdown(
        &state.events,
        state.db.clone(),
        state.policy.clone(),
        caller.user_id().to_owned(),
        caller.api_key(),
        caller.session_id().map(str::to_owned),
        state.shutdown.clone(),
    );
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response();
    response.headers_mut().insert(
        "x-accel-buffering",
        axum::http::HeaderValue::from_static("no"),
    );
    response
}

#[cfg(test)]
mod tests {
    use unseenarr_core::permission::EffectivePermissions;

    use super::*;

    #[test]
    fn actor_of_marks_agent_callers() {
        let caller = Caller::new(
            "user-1",
            EffectivePermissions::new(false, ["library:read"]),
            None,
            None,
        );
        assert_eq!(actor_of(&caller), "user-1");
        assert_eq!(actor_of(&caller.with_agent("assistant")), "agent:assistant");
    }
}
