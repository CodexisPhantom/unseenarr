//! Notification targets and their delivery (docs/04-database.md,
//! "Notification tables"). The URL is write-only: it often carries a secret
//! token, so no response and no audit entry shows it.
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::notifications::{EVENTS, NotificationError, Values};
use db::secret::{Secret, decrypt, encrypt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unseenarr_core::http::check_url_text;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Supported target kinds.
pub const WEBHOOK: &str = "webhook";
pub const DISCORD: &str = "discord";
/// Sends before a delivery is dropped.
pub const MAX_ATTEMPTS: i32 = 3;
/// A failed delivery waits this long, times the attempts made.
pub const RETRY_SECONDS: u64 = 60;
/// How often the scheduler sends the due deliveries.
pub const DELIVERY_INTERVAL_SECONDS: u64 = 15;

const BATCH: u64 = 50;
const MAX_ERROR_CHARS: usize = 500;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationTarget {
    id: i32,
    name: String,
    /// `webhook` or `discord`.
    kind: String,
    /// The URL itself is never returned.
    has_url: bool,
    /// A URL is stored but cannot be decrypted: enter it again.
    url_must_be_reentered: bool,
    /// `grabbed`, `imported` and `failed`.
    events: Vec<String>,
    enabled: bool,
    created_at: String,
}

fn default_kind() -> String {
    WEBHOOK.to_owned()
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewNotificationTarget {
    name: String,
    /// `webhook` or `discord`. Defaults to `webhook`.
    #[serde(default = "default_kind")]
    kind: String,
    /// Stored encrypted and never returned.
    url: String,
    /// At least one of `grabbed`, `imported` and `failed`.
    events: Vec<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationTargetPatch {
    name: Option<String>,
    /// Absent keeps the stored URL.
    url: Option<String>,
    events: Option<Vec<String>>,
    enabled: Option<bool>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "notifications");
    Problem::internal()
}

fn notification_error(error: NotificationError) -> Problem {
    match error {
        NotificationError::NotFound => Problem::not_found(),
        NotificationError::NameTaken => {
            Problem::conflict("name_taken", "A notification target has this name")
        }
        NotificationError::Db(error) => failed(error),
    }
}

fn events_of(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter_map(|event| event.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn response(
    state: &AppState,
    model: db::entities::notification_targets::Model,
) -> NotificationTarget {
    let readable = decrypt(&state.secrets, &model.url).is_ok();
    NotificationTarget {
        id: model.id,
        name: model.name,
        kind: model.kind,
        has_url: readable,
        url_must_be_reentered: !readable,
        events: events_of(&model.events),
        enabled: model.enabled,
        created_at: model.created_at,
    }
}

async fn load(
    state: &AppState,
    id: i32,
) -> Result<db::entities::notification_targets::Model, Problem> {
    db::notifications::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// Validates the events and returns them once each, in [`EVENTS`] order.
fn checked_events(events: &[String]) -> Result<Vec<String>, Problem> {
    if let Some(unknown) = events.iter().find(|e| !EVENTS.contains(&e.as_str())) {
        return Err(Problem::validation(
            "events",
            &format!("`{unknown}` is not an event"),
        ));
    }
    let ordered: Vec<String> = EVENTS
        .iter()
        .filter(|event| events.iter().any(|e| e == **event))
        .map(|event| (*event).to_owned())
        .collect();
    if ordered.is_empty() {
        return Err(Problem::validation("events", "must select at least one"));
    }
    Ok(ordered)
}

fn checked_name(name: &str) -> Result<String, Problem> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(Problem::validation("name", "must not be empty"));
    }
    Ok(name)
}

/// Checks the URL and returns it encrypted.
fn encrypted_url(state: &AppState, url: &str) -> Result<String, Problem> {
    let url = url.trim();
    if let Err(error) = check_url_text(url) {
        return Err(Problem::validation("url", &error.to_string()));
    }
    Ok(encrypt(&state.secrets, &Secret::new(url)))
}

/// Every notification target, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v1/settings/notifications",
    tag = "settings",
    responses(
        (status = 200, description = "The notification targets", body = Vec<NotificationTarget>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_targets(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<NotificationTarget>>, Problem> {
    let targets = db::notifications::list(&state.db).await.map_err(failed)?;
    Ok(Json(
        targets
            .into_iter()
            .map(|model| response(&state, model))
            .collect(),
    ))
}

/// Adds a notification target. The URL is stored encrypted.
#[utoipa::path(
    post,
    path = "/api/v1/settings/notifications",
    tag = "settings",
    request_body = NewNotificationTarget,
    responses(
        (status = 201, description = "The new target", body = NotificationTarget),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_target(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewNotificationTarget>,
) -> Result<(StatusCode, Json<NotificationTarget>), Problem> {
    let name = checked_name(&body.name)?;
    if !matches!(body.kind.as_str(), WEBHOOK | DISCORD) {
        return Err(Problem::validation(
            "kind",
            "must be `webhook` or `discord`",
        ));
    }
    let url = encrypted_url(&state, &body.url)?;
    let events = checked_events(&body.events)?;
    let created = db::notifications::create(
        &state.db,
        Values {
            name,
            kind: body.kind,
            url,
            events,
            enabled: body.enabled,
        },
    )
    .await
    .map_err(notification_error)?;
    let event = Event::new("notification.created")
        .target("notification", created.id)
        .data(json!({ "name": created.name, "kind": created.kind }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(response(&state, created))))
}

/// Changes a notification target. A request without `url` keeps the stored
/// URL. The kind cannot change.
#[utoipa::path(
    patch,
    path = "/api/v1/settings/notifications/{id}",
    tag = "settings",
    params(("id" = i32, Path, description = "Notification target id")),
    request_body = NotificationTargetPatch,
    responses(
        (status = 200, description = "The changed target", body = NotificationTarget),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such target", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_target(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<NotificationTargetPatch>,
) -> Result<Json<NotificationTarget>, Problem> {
    let current = load(&state, id).await?;
    let before = response(&state, current.clone());
    let url_changed = body.url.is_some();
    let url = match &body.url {
        Some(url) => encrypted_url(&state, url)?,
        None => current.url,
    };
    let name = checked_name(body.name.as_deref().unwrap_or(&before.name))?;
    let events = checked_events(body.events.as_deref().unwrap_or(&before.events))?;
    let updated = db::notifications::update(
        &state.db,
        id,
        Values {
            name,
            kind: before.kind.clone(),
            url,
            events,
            enabled: body.enabled.unwrap_or(before.enabled),
        },
    )
    .await
    .map_err(notification_error)?;
    let after = response(&state, updated);
    let mut changes = Changes::new()
        .field("name", &before.name, &after.name)
        .field("kind", &before.kind, &after.kind)
        .field("events", &before.events, &after.events)
        .field("enabled", before.enabled, after.enabled);
    if url_changed {
        changes = changes.secret("url");
    }
    let event = Event::new("notification.updated")
        .target("notification", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// Deletes a notification target and its pending deliveries.
#[utoipa::path(
    delete,
    path = "/api/v1/settings/notifications/{id}",
    tag = "settings",
    params(("id" = i32, Path, description = "Notification target id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such target", body = Problem),
    )
)]
pub async fn delete_target(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let current = load(&state, id).await?;
    db::notifications::delete(&state.db, id)
        .await
        .map_err(notification_error)?;
    let event = Event::new("notification.deleted")
        .target("notification", id)
        .data(json!({ "name": current.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Queues one delivery per enabled target that selected `event`. The payload
/// gains an `event` field. Never fails the caller: a problem is logged.
pub async fn notify(state: &AppState, event: &str, mut payload: Value) {
    if let Some(object) = payload.as_object_mut() {
        object.insert("event".to_owned(), json!(event));
    }
    let targets = match db::notifications::subscribed(&state.db, event).await {
        Ok(targets) => targets,
        Err(error) => {
            tracing::warn!(%error, event, "could not list notification targets");
            return;
        }
    };
    for target in targets {
        if let Err(error) = db::notifications::enqueue(&state.db, target.id, event, &payload).await
        {
            tracing::warn!(%error, target = target.id, event, "could not queue a notification");
        }
    }
}

fn discord_content(event: &str, payload: &Value) -> String {
    let title = ["movieTitle", "releaseTitle"]
        .iter()
        .find_map(|key| payload.get(key).and_then(Value::as_str))
        .unwrap_or("a movie");
    match event {
        "grabbed" => format!("Grabbed {title}"),
        "imported" => format!("Imported {title}"),
        "failed" => match payload.get("message").and_then(Value::as_str) {
            Some(message) if !message.is_empty() => format!("Failed {title}: {message}"),
            _ => format!("Failed {title}"),
        },
        other => other.to_owned(),
    }
}

/// Sends every due delivery and returns how many succeeded. A failure waits
/// and tries again, up to [`MAX_ATTEMPTS`] sends in all.
pub async fn deliver_pending(state: &AppState) -> usize {
    let due = match db::notifications::due(&state.db, &db::now(), BATCH).await {
        Ok(due) => due,
        Err(error) => {
            tracing::warn!(%error, "could not list due notifications");
            return 0;
        }
    };
    let mut sent = 0;
    for delivery in due {
        if deliver(state, &delivery).await {
            sent += 1;
        }
    }
    sent
}

async fn drop_delivery(state: &AppState, id: i32) {
    if let Err(error) = db::notifications::remove_delivery(&state.db, id).await {
        tracing::warn!(%error, delivery = id, "could not remove a notification");
    }
}

/// Sends one delivery. True when the target accepted it.
async fn deliver(
    state: &AppState,
    delivery: &db::entities::notification_deliveries::Model,
) -> bool {
    let id = delivery.id;
    let target = match db::notifications::find(&state.db, delivery.target_id).await {
        Ok(Some(target)) if target.enabled => target,
        Ok(_) => {
            drop_delivery(state, id).await;
            return false;
        }
        Err(error) => {
            tracing::warn!(%error, delivery = id, "could not load a notification target");
            return false;
        }
    };
    let Ok(url) = decrypt(&state.secrets, &target.url) else {
        tracing::warn!(
            target = target.id,
            "notification URL is unreadable; dropped"
        );
        drop_delivery(state, id).await;
        return false;
    };
    let body = match target.kind.as_str() {
        WEBHOOK => delivery.payload.clone(),
        DISCORD => json!({ "content": discord_content(&delivery.event, &delivery.payload) }),
        kind => {
            tracing::warn!(
                target = target.id,
                kind,
                "unknown notification kind; dropped"
            );
            drop_delivery(state, id).await;
            return false;
        }
    };
    let result = match state.http.post(url.expose()) {
        Ok(request) => request
            .json(&body)
            .send()
            .await
            // The URL often carries a secret token: keep it out of the stored
            // and logged error.
            .map_err(|error| error.without_url().to_string())
            .and_then(|response| {
                let status = response.status();
                if status.is_success() {
                    Ok(())
                } else {
                    Err(format!("HTTP {}", status.as_u16()))
                }
            }),
        Err(error) => Err(error.to_string()),
    };
    let error = match result {
        Ok(()) => {
            drop_delivery(state, id).await;
            return true;
        }
        Err(error) => error.chars().take(MAX_ERROR_CHARS).collect::<String>(),
    };
    let attempts = delivery.attempts + 1;
    if attempts >= MAX_ATTEMPTS {
        tracing::warn!(target = target.id, event = %delivery.event, %error, "notification dropped after its last attempt");
        drop_delivery(state, id).await;
    } else {
        let next = db::notifications::later(RETRY_SECONDS * attempts as u64);
        if let Err(db_error) = db::notifications::retry(&state.db, id, &error, &next).await {
            tracing::warn!(error = %db_error, delivery = id, "could not schedule a notification retry");
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_text_per_event() {
        let payload =
            json!({ "movieTitle": "Heat", "releaseTitle": "Heat.1995", "message": "disk full" });
        assert_eq!(discord_content("grabbed", &payload), "Grabbed Heat");
        assert_eq!(discord_content("imported", &payload), "Imported Heat");
        assert_eq!(
            discord_content("failed", &payload),
            "Failed Heat: disk full"
        );
        assert_eq!(
            discord_content("failed", &json!({ "releaseTitle": "Heat.1995" })),
            "Failed Heat.1995"
        );
        assert_eq!(discord_content("failed", &json!({})), "Failed a movie");
        assert_eq!(discord_content("other", &json!({})), "other");
    }

    #[test]
    fn events_are_validated_ordered_and_deduplicated() {
        let ok = |events: &[&str]| {
            checked_events(&events.iter().map(|e| (*e).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(
            ok(&["failed", "grabbed", "failed"]).unwrap(),
            ["grabbed", "failed"]
        );
        assert!(ok(&[]).is_err());
        assert!(ok(&["grabbed", "deleted"]).is_err());
    }
}
