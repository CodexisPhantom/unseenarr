//! Notification targets and their delivery (docs/04-database.md,
//! "Notification tables"). The URL is write-only: it often carries a secret
//! token, so no response and no audit entry shows it.
use std::borrow::Cow;

use arr_compat::radarr::dto::MediaInfoResource as RadarrMediaInfo;
use arr_compat::radarr::map::{FileView, MovieView};
use arr_compat::radarr::webhook as radarr_webhook;
use arr_compat::sonarr::dto::{MediaInfoResource as SonarrMediaInfo, ReleaseType};
use arr_compat::sonarr::map::{EpisodeFileView, EpisodeView, SeriesView};
use arr_compat::sonarr::webhook as sonarr_webhook;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::notifications::{EVENTS, NotificationError, Values};
use db::secret::{Secret, decrypt, encrypt};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unseenarr_core::http::check_url_text;
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};
use utoipa::{PartialSchema, ToSchema};

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// Supported target kinds.
pub const WEBHOOK: &str = "webhook";
pub const DISCORD: &str = "discord";
/// A generic webhook with the Radarr payload shape.
pub const RADARR_WEBHOOK: &str = "radarr_webhook";
/// A generic webhook with the Sonarr payload shape.
pub const SONARR_WEBHOOK: &str = "sonarr_webhook";
/// Default sends before a delivery is dropped. The setting
/// [`MAX_ATTEMPTS_KEY`] overrides it (docs/10-configuration.md).
pub const MAX_ATTEMPTS: i32 = 3;
/// Default wait before a retry, times the attempts made. The setting
/// [`RETRY_SECONDS_KEY`] overrides it (docs/10-configuration.md).
pub const RETRY_SECONDS: u64 = 60;
/// Default scheduler interval for sending due deliveries. The setting
/// [`DELIVERY_INTERVAL_KEY`] overrides it (docs/10-configuration.md).
pub const DELIVERY_INTERVAL_SECONDS: u64 = 15;
/// Setting for the delivery interval, in seconds.
pub const DELIVERY_INTERVAL_KEY: &str = "tasks.notifications_delivery_interval_seconds";
/// Setting for the sends before a delivery is dropped.
pub const MAX_ATTEMPTS_KEY: &str = "notifications.max_attempts";
/// Setting for the base retry wait, in seconds; the wait is this times the
/// attempts made.
pub const RETRY_SECONDS_KEY: &str = "notifications.retry_seconds";

pub(crate) const MAX_DELIVERY_INTERVAL_SECONDS: i64 = 86_400;
const MAX_CONFIGURED_ATTEMPTS: i64 = 100;
const MAX_RETRY_SECONDS: i64 = 86_400;
const BATCH: u64 = 50;
const MAX_ERROR_CHARS: usize = 500;

/// The selectable notification events as a string enum in OpenAPI, so the
/// generated TypeScript `NotificationEvent` type cannot drift from `db`.
pub struct NotificationEventName;

impl PartialSchema for NotificationEventName {
    fn schema() -> RefOr<Schema> {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .description(Some("One event a notification target can select."))
            .enum_values(Some(EVENTS.iter().copied()))
            .into()
    }
}

impl ToSchema for NotificationEventName {
    fn name() -> Cow<'static, str> {
        Cow::Borrowed("NotificationEvent")
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationTarget {
    id: i32,
    name: String,
    /// `webhook`, `discord`, `radarr_webhook` or `sonarr_webhook`.
    kind: String,
    /// The URL itself is never returned.
    has_url: bool,
    /// A URL is stored but cannot be decrypted: enter it again.
    url_must_be_reentered: bool,
    /// `grabbed`, `imported`, `failed`, the request events
    /// `request_created`, `request_approved`, `request_denied` and
    /// `request_fulfilled`, and the seeding events `seeding_stopped` and
    /// `seeding_disappeared`. The `radarr_webhook` and `sonarr_webhook`
    /// kinds only send `grabbed` and `imported`.
    #[schema(value_type = Vec<NotificationEventName>)]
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
    /// `webhook`, `discord`, `radarr_webhook` or `sonarr_webhook`.
    /// Defaults to `webhook`.
    #[serde(default = "default_kind")]
    kind: String,
    /// Stored encrypted and never returned.
    url: String,
    /// At least one of `grabbed`, `imported`, `failed`, the request events
    /// and the seeding events in [`db::notifications::EVENTS`]. The
    /// `radarr_webhook` and `sonarr_webhook` kinds only send `grabbed` and
    /// `imported`, so the other events are rejected for them.
    #[schema(value_type = Vec<NotificationEventName>)]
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
    #[schema(value_type = Option<Vec<NotificationEventName>>)]
    events: Option<Vec<String>>,
    enabled: Option<bool>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDeliverySettings {
    /// Seconds between scheduled notification delivery runs (1 to 86400).
    delivery_interval_seconds: i64,
    /// Failed sends before a delivery is dropped (1 to 100).
    max_attempts: i64,
    /// Base retry wait in seconds, multiplied by the number of attempts (1 to 86400).
    retry_seconds: i64,
    /// Fields set by environment variables; they are read-only.
    overridden: Vec<&'static str>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDeliverySettingsPatch {
    delivery_interval_seconds: Option<i64>,
    max_attempts: Option<i64>,
    retry_seconds: Option<i64>,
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
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<db::entities::notification_targets::Model, Problem> {
    db::notifications::find(db, id)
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

fn is_arr_kind(kind: &str) -> bool {
    matches!(kind, RADARR_WEBHOOK | SONARR_WEBHOOK)
}

/// Validates the events for one kind. The arr-shaped kinds have no
/// payload shape for `failed` or the request events, so selecting any
/// of those for one is refused instead of being stored and then
/// silently dropped at delivery.
fn checked_kind_events(kind: &str, events: &[String]) -> Result<Vec<String>, Problem> {
    let ordered = checked_events(events)?;
    if is_arr_kind(kind)
        && let Some(event) = ordered
            .iter()
            .find(|event| !matches!(event.as_str(), "grabbed" | "imported"))
    {
        return Err(Problem::validation(
            "events",
            &format!(
                "`{event}` is not supported for `{kind}` targets; they only send `grabbed` and `imported`"
            ),
        ));
    }
    Ok(ordered)
}

/// The public URL sent as `applicationUrl` in arr webhook payloads: the
/// origin of `UNSEENARR_BASE_URL` plus its sub-path, or empty when no
/// base URL is configured.
fn application_url_from(origin: Option<&str>, base_path: &str) -> String {
    match origin {
        Some(origin) => format!("{origin}{base_path}"),
        None => String::new(),
    }
}

fn application_url(state: &AppState) -> String {
    application_url_from(state.base_origin.as_deref(), &state.base_path)
}

/// Clamps a parsed setting to its supported range; unparsable values use the
/// default instead.
fn bounded_or(value: Option<i64>, default: i64, maximum: i64) -> i64 {
    value.unwrap_or(default).clamp(1, maximum.max(1))
}

/// Reads one whole-number setting (environment override first, then the
/// table), falling back to `default` and clamping to the supported range.
async fn setting_i64(state: &AppState, key: &str, default: i64, maximum: i64) -> i64 {
    let value = if let Some(raw) = state.settings_overrides.get(key) {
        raw.expose().trim().parse::<i64>().ok()
    } else {
        db::settings::get_i64(&state.db, key).await.ok().flatten()
    };
    bounded_or(value, default, maximum)
}

async fn max_attempts(state: &AppState) -> i32 {
    i32::try_from(
        setting_i64(
            state,
            MAX_ATTEMPTS_KEY,
            i64::from(MAX_ATTEMPTS),
            MAX_CONFIGURED_ATTEMPTS,
        )
        .await,
    )
    .unwrap_or(MAX_ATTEMPTS)
}

async fn retry_seconds(state: &AppState) -> u64 {
    u64::try_from(
        setting_i64(
            state,
            RETRY_SECONDS_KEY,
            RETRY_SECONDS as i64,
            MAX_RETRY_SECONDS,
        )
        .await,
    )
    .unwrap_or(RETRY_SECONDS)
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

const DELIVERY_SETTINGS_FIELDS: [(&str, &str); 3] = [
    ("deliveryIntervalSeconds", DELIVERY_INTERVAL_KEY),
    ("maxAttempts", MAX_ATTEMPTS_KEY),
    ("retrySeconds", RETRY_SECONDS_KEY),
];

async fn current_delivery_settings(state: &AppState) -> NotificationDeliverySettings {
    NotificationDeliverySettings {
        delivery_interval_seconds: setting_i64(
            state,
            DELIVERY_INTERVAL_KEY,
            DELIVERY_INTERVAL_SECONDS as i64,
            MAX_DELIVERY_INTERVAL_SECONDS,
        )
        .await,
        max_attempts: setting_i64(
            state,
            MAX_ATTEMPTS_KEY,
            i64::from(MAX_ATTEMPTS),
            MAX_CONFIGURED_ATTEMPTS,
        )
        .await,
        retry_seconds: retry_seconds(state).await as i64,
        overridden: DELIVERY_SETTINGS_FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    }
}

/// Reads the notification delivery schedule and retry limits.
#[utoipa::path(
    get,
    path = "/api/v1/settings/notifications/delivery",
    operation_id = "get_notification_delivery_settings",
    tag = "settings",
    responses(
        (status = 200, description = "Notification delivery settings", body = NotificationDeliverySettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_delivery_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Json<NotificationDeliverySettings> {
    Json(current_delivery_settings(&state).await)
}

/// Changes the notification delivery schedule and retry limits.
#[utoipa::path(
    put,
    path = "/api/v1/settings/notifications/delivery",
    operation_id = "update_notification_delivery_settings",
    tag = "settings",
    request_body = NotificationDeliverySettingsPatch,
    responses(
        (status = 200, description = "Notification delivery settings after the change", body = NotificationDeliverySettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_delivery_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NotificationDeliverySettingsPatch>,
) -> Result<Json<NotificationDeliverySettings>, Problem> {
    for ((field, key), (value, minimum, maximum)) in DELIVERY_SETTINGS_FIELDS.iter().zip([
        (
            body.delivery_interval_seconds,
            1,
            MAX_DELIVERY_INTERVAL_SECONDS,
        ),
        (body.max_attempts, 1, MAX_CONFIGURED_ATTEMPTS),
        (body.retry_seconds, 1, MAX_RETRY_SECONDS),
    ]) {
        let Some(value) = value else { continue };
        if state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
        if !(minimum..=maximum).contains(&value) {
            return Err(Problem::validation(
                field,
                &format!("must be between {minimum} and {maximum}"),
            ));
        }
    }

    let before = current_delivery_settings(&state).await;
    if let Some(value) = body.delivery_interval_seconds {
        db::settings::set_i64(&state.db, DELIVERY_INTERVAL_KEY, value)
            .await
            .map_err(failed)?;
        state.reschedule_tasks();
    }
    if let Some(value) = body.max_attempts {
        db::settings::set_i64(&state.db, MAX_ATTEMPTS_KEY, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = body.retry_seconds {
        db::settings::set_i64(&state.db, RETRY_SECONDS_KEY, value)
            .await
            .map_err(failed)?;
    }
    let after = current_delivery_settings(&state).await;
    let changes = Changes::new()
        .field(
            "deliveryIntervalSeconds",
            before.delivery_interval_seconds,
            after.delivery_interval_seconds,
        )
        .field("maxAttempts", before.max_attempts, after.max_attempts)
        .field("retrySeconds", before.retry_seconds, after.retry_seconds);
    let event = Event::new("setting.updated")
        .target("setting", "notifications_delivery")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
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
    if !matches!(
        body.kind.as_str(),
        WEBHOOK | DISCORD | RADARR_WEBHOOK | SONARR_WEBHOOK
    ) {
        return Err(Problem::validation(
            "kind",
            "must be `webhook`, `discord`, `radarr_webhook` or `sonarr_webhook`",
        ));
    }
    let url = encrypted_url(&state, &body.url)?;
    let events = checked_kind_events(&body.kind, &body.events)?;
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
    let url_changed = body.url.is_some();
    let new_url = match &body.url {
        Some(url) => Some(encrypted_url(&state, url)?),
        None => None,
    };
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<
        (
            db::entities::notification_targets::Model,
            db::entities::notification_targets::Model,
        ),
        Problem,
    > = async {
        let current = load(&txn, id).await?;
        let url = match new_url {
            Some(url) => url,
            None => current.url.clone(),
        };
        let name = checked_name(body.name.as_deref().unwrap_or(&current.name))?;
        let current_events = events_of(&current.events);
        let events = checked_kind_events(
            &current.kind,
            body.events.as_deref().unwrap_or(&current_events),
        )?;
        let updated = db::notifications::update_in(
            &txn,
            id,
            Values {
                name,
                kind: current.kind.clone(),
                url,
                events,
                enabled: body.enabled.unwrap_or(current.enabled),
            },
        )
        .await
        .map_err(notification_error)?;
        Ok((current, updated))
    }
    .await;
    let (current, updated) = match result {
        Ok(pair) => {
            txn.commit().await.map_err(failed)?;
            pair
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback notification target update");
            }
            return Err(problem);
        }
    };
    let before = response(&state, current);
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
    let current = load(&state.db, id).await?;
    db::notifications::delete(&state.db, id)
        .await
        .map_err(notification_error)?;
    let event = Event::new("notification.deleted")
        .target("notification", id)
        .data(json!({ "name": current.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends a `Test` payload to one target, queued like any other delivery.
#[utoipa::path(
    post,
    path = "/api/v1/settings/notifications/{id}/test",
    tag = "settings",
    params(("id" = i32, Path, description = "Notification target id")),
    responses(
        (status = 204, description = "The test was queued"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such target", body = Problem),
    )
)]
pub async fn test_target(
    _: Require<SettingsManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    load(&state.db, id).await?;
    db::notifications::enqueue(&state.db, id, "test", &json!({ "event": "test" }))
        .await
        .map_err(failed)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Whether a target of this kind sends this event. The arr-shaped kinds only
/// send `grabbed` and `imported`: series and movie payloads have no failure
/// shape.
fn supports_arr(kind: &str, event: &str) -> bool {
    is_arr_kind(kind) && matches!(event, "grabbed" | "imported")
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
        if matches!(target.kind.as_str(), RADARR_WEBHOOK | SONARR_WEBHOOK)
            && !supports_arr(&target.kind, event)
        {
            continue;
        }
        if let Err(error) = db::notifications::enqueue(&state.db, target.id, event, &payload).await
        {
            tracing::warn!(%error, target = target.id, event, "could not queue a notification");
        }
    }
}

fn discord_content(event: &str, payload: &Value) -> String {
    let title = ["movieTitle", "showTitle", "releaseTitle", "title"]
        .iter()
        .find_map(|key| payload.get(key).and_then(Value::as_str))
        .unwrap_or("a movie");
    match event {
        "grabbed" => format!("Grabbed {title}"),
        "imported" => match payload.get("message").and_then(Value::as_str) {
            Some(message) if !message.is_empty() => format!("Imported {title}: {message}"),
            _ => format!("Imported {title}"),
        },
        "request_created" => format!("Requested {title}"),
        "request_approved" => format!("Approved request for {title}"),
        "request_denied" => format!("Denied request for {title}"),
        "request_fulfilled" => format!("Fulfilled request for {title}"),
        "test" => "Test notification".to_owned(),
        "failed" => match payload.get("message").and_then(Value::as_str) {
            Some(message) if !message.is_empty() => format!("Failed {title}: {message}"),
            _ => format!("Failed {title}"),
        },
        "seeding_stopped" => {
            format!("Seeding stopped for {title} with an open seeding obligation")
        }
        "seeding_disappeared" => {
            format!("Seeding torrent disappeared for {title} with an open seeding obligation")
        }
        other => other.to_owned(),
    }
}

/// Sends every due delivery and returns how many succeeded. A failure waits
/// and tries again, up to the configured `notifications.max_attempts` sends
/// in all (default [`MAX_ATTEMPTS`]).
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

fn join_path(root: &str, name: &str) -> String {
    if is_absolute_path(name) {
        return name.to_owned();
    }
    let separator = if root.contains('\\') && !root.contains('/') {
        '\\'
    } else {
        '/'
    };
    format!("{}{separator}{name}", root.trim_end_matches(['/', '\\']))
}

fn is_absolute_path(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return true;
    }
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn movie_file_view(file: &db::entities::movie_files::Model) -> FileView {
    let languages = file
        .languages
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
        .unwrap_or_default();
    let media_info = file
        .media_info
        .as_ref()
        .and_then(|value| serde_json::from_value::<RadarrMediaInfo>(value.clone()).ok());
    FileView {
        id: file.id,
        relative_path: file.relative_path.clone(),
        size: file.size,
        quality_id: file.quality_id,
        release_group: file.release_group.clone(),
        edition: file.edition.clone(),
        scene_name: file.scene_name.clone(),
        languages,
        media_info,
        added_at: file.added_at.clone(),
        custom_formats: Vec::new(),
        custom_format_score: None,
    }
}

/// A movie as the Radarr webhook needs it, with its tag names.
async fn movie_view(state: &AppState, movie_id: i32) -> Option<(MovieView, Vec<String>)> {
    let stored = match db::movies::find(&state.db, movie_id).await {
        Ok(Some(stored)) => stored,
        Ok(None) => {
            tracing::warn!(
                movie = movie_id,
                "notification download has no movie; dropped"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(%error, "could not load the notification movie; dropped");
            return None;
        }
    };
    let root_folder_path =
        match db::root_folders::find(&state.db, stored.model.root_folder_id).await {
            Ok(folder) => folder.map(|folder| folder.path).unwrap_or_default(),
            Err(error) => {
                tracing::warn!(%error, "could not load the notification root folder; dropped");
                return None;
            }
        };
    let files = match db::movies::files_of(&state.db, movie_id).await {
        Ok(files) => files,
        Err(error) => {
            tracing::warn!(%error, "could not load the notification files; dropped");
            return None;
        }
    };
    let primary = stored
        .profiles
        .iter()
        .find(|profile| profile.is_primary)
        .or_else(|| stored.profiles.first());
    let file = primary
        .and_then(|profile| profile.file_id)
        .and_then(|id| files.iter().find(|file| file.id == id))
        .map(movie_file_view);
    let model = &stored.model;
    let tag_names = match db::tags::list(&state.db).await {
        Ok(tags) => tags
            .into_iter()
            .filter(|tag| stored.tags.contains(&tag.id))
            .map(|tag| tag.label)
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "could not load the notification tag names");
            Vec::new()
        }
    };
    let view = MovieView {
        id: model.id,
        tmdb_id: model.tmdb_id,
        imdb_id: model.imdb_id.clone(),
        title: model.title.clone(),
        original_title: model.original_title.clone(),
        original_language: model.original_language.clone(),
        sort_title: model.sort_title.clone(),
        year: model.year,
        overview: model.overview.clone(),
        runtime: model.runtime,
        status: model.status.clone(),
        in_cinemas: model.in_cinemas.clone(),
        digital_release: model.digital_release.clone(),
        physical_release: model.physical_release.clone(),
        poster_path: model.poster_path.clone(),
        root_folder_path,
        folder_name: model.folder_name.clone(),
        monitored: model.monitored,
        minimum_availability: model.minimum_availability.clone(),
        added_at: model.added_at.clone(),
        tags: stored.tags.clone(),
        quality_profile_id: primary.map_or(0, |profile| profile.quality_profile_id),
        file,
        collection: None,
        genres: db::movies::genre_labels(model),
    };
    Some((view, tag_names))
}

async fn indexer_name(state: &AppState, indexer_id: Option<i32>) -> String {
    match indexer_id {
        Some(id) => match db::indexers::find(&state.db, id).await {
            Ok(Some(indexer)) => indexer.model.name,
            Ok(None) => String::new(),
            Err(error) => {
                tracing::warn!(%error, "could not load the notification indexer");
                String::new()
            }
        },
        None => String::new(),
    }
}

async fn download_client_parts(
    state: &AppState,
    id: Option<i32>,
) -> (Option<String>, Option<String>) {
    match id {
        Some(id) => match db::download_clients::find(&state.db, id).await {
            Ok(Some(client)) => (Some(client.model.name), Some(client.model.kind)),
            Ok(None) => (None, None),
            Err(error) => {
                tracing::warn!(%error, "could not load the notification download client");
                (None, None)
            }
        },
        None => (None, None),
    }
}

fn payload_id(payload: &Value, key: &str) -> Option<i32> {
    payload
        .get(key)
        .and_then(Value::as_i64)
        .and_then(|id| i32::try_from(id).ok())
}

/// The imported episode file of a payload: `fileId`, or the first of
/// `episodeFileIds` on deliveries queued before per-file payloads existed.
fn payload_file_id(payload: &Value) -> Option<i32> {
    payload_id(payload, "fileId").or_else(|| {
        payload
            .get("episodeFileIds")?
            .as_array()?
            .first()?
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
    })
}

fn episode_view(episode: &db::entities::episodes::Model) -> EpisodeView {
    EpisodeView {
        id: episode.id,
        series_id: episode.show_id,
        tvdb_id: episode.tvdb_id,
        season_number: episode.season_number,
        episode_number: episode.episode_number,
        absolute_number: episode.absolute_number,
        title: episode.title.clone(),
        overview: episode.overview.clone(),
        air_date: episode.air_date.clone(),
        air_date_utc: episode.air_date_utc.clone(),
        runtime: episode.runtime,
        monitored: episode.monitored,
        file: None,
    }
}

fn radarr_deleted_files(folder: &str, payload: &Value) -> Vec<radarr_webhook::DeletedFileView> {
    payload
        .get("deletedFiles")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| {
                    let relative = file.get("relativePath")?.as_str()?.to_owned();
                    Some(radarr_webhook::DeletedFileView {
                        path: join_path(folder, &relative),
                        id: payload_id(file, "id")?,
                        relative_path: relative,
                        size: file.get("size")?.as_i64()?,
                        quality_id: payload_id(file, "qualityId")?,
                        release_group: file
                            .get("releaseGroup")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        scene_name: file
                            .get("sceneName")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        date_added: file
                            .get("addedAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        languages: Vec::new(),
                        media_info: None,
                        source_path: String::new(),
                        recycle_bin_path: String::new(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The Radarr-shaped body for one delivery. `None` drops the delivery: the
/// movie or the download it points at is gone.
async fn build_radarr(state: &AppState, event: &str, payload: &Value) -> Option<Value> {
    let application_url = application_url(state);
    if event == "test" {
        return Some(radarr_webhook::test_payload("Unseenarr", &application_url));
    }
    let download_id = payload_id(payload, "downloadId")?;
    let download = match db::downloads::find(&state.db, download_id).await {
        Ok(Some(download)) => download,
        Ok(None) => {
            tracing::warn!(
                download = download_id,
                "notification download is gone; dropped"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(%error, "could not load the notification download; dropped");
            return None;
        }
    };
    let movie_id = download
        .movie_id
        .or_else(|| payload_id(payload, "movieId"))?;
    let (view, tag_names) = movie_view(state, movie_id).await?;
    let (client_name, client_kind) =
        download_client_parts(state, download.download_client_id).await;
    let indexer = indexer_name(state, download.indexer_id).await;
    let client = radarr_webhook::DownloadClientInfo {
        name: client_name,
        kind: client_kind,
        client_download_id: (!download.client_download_id.is_empty())
            .then(|| download.client_download_id.clone()),
    };
    let formats = radarr_webhook::CustomFormatInfo {
        custom_formats: Vec::new(),
        custom_format_score: download.custom_format_score,
    };
    match event {
        "grabbed" => {
            let release = radarr_webhook::ReleaseView {
                quality_id: download.quality_id,
                quality_version: 1,
                release_group: String::new(),
                release_title: download.release_title.clone(),
                indexer,
                size: download.size,
                custom_format_score: download.custom_format_score,
                custom_formats: Vec::new(),
                languages: Vec::new(),
                indexer_flags: Vec::new(),
            };
            let context = radarr_webhook::RequestContext {
                client: &client,
                tag_names: &tag_names,
                custom_format_info: &formats,
                instance_name: "Unseenarr",
                application_url: &application_url,
            };
            Some(radarr_webhook::grab_payload(&view, &release, &context))
        }
        "imported" => {
            let folder = if view.root_folder_path.is_empty() || view.folder_name.is_empty() {
                String::new()
            } else {
                join_path(&view.root_folder_path, &view.folder_name)
            };
            let files = match db::movies::files_of(&state.db, movie_id).await {
                Ok(files) => files,
                Err(error) => {
                    tracing::warn!(%error, "could not load the notification files; dropped");
                    return None;
                }
            };
            let file = payload_id(payload, "fileId")
                .and_then(|id| files.iter().find(|file| file.id == id))
                .map(movie_file_view)
                .or_else(|| view.file.clone());
            let Some(file) = file else {
                tracing::warn!(movie = movie_id, "notification import has no file; dropped");
                return None;
            };
            let release = radarr_webhook::GrabbedReleaseView {
                release_title: download.release_title.clone(),
                indexer,
                size: download.size,
                indexer_flags: Vec::new(),
            };
            let is_upgrade = payload
                .get("isUpgrade")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let deleted = radarr_deleted_files(&folder, payload);
            let deleted = if deleted.is_empty() {
                None
            } else {
                Some(deleted)
            };
            let context = radarr_webhook::RequestContext {
                client: &client,
                tag_names: &tag_names,
                custom_format_info: &formats,
                instance_name: "Unseenarr",
                application_url: &application_url,
            };
            Some(radarr_webhook::download_payload(
                &view, &file, &release, is_upgrade, deleted, &context,
            ))
        }
        other => {
            tracing::warn!(
                event = other,
                "arr webhook kind cannot send this event; dropped"
            );
            None
        }
    }
}

fn episode_file_view(
    file: &db::entities::episode_files::Model,
    season_number: i32,
) -> EpisodeFileView {
    let languages = file
        .languages
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
        .unwrap_or_default();
    let media_info = file
        .media_info
        .as_ref()
        .and_then(|value| serde_json::from_value::<SonarrMediaInfo>(value.clone()).ok());
    EpisodeFileView {
        id: file.id,
        series_id: file.show_id,
        season_number,
        relative_path: file.relative_path.clone(),
        size: file.size,
        quality_id: file.quality_id,
        release_group: file.release_group.clone(),
        scene_name: file.scene_name.clone(),
        languages,
        release_type: ReleaseType::Unknown,
        media_info,
        custom_formats: Vec::new(),
        custom_format_score: 0,
        quality_cutoff_not_met: false,
        added_at: file.added_at.clone(),
    }
}

fn sonarr_deleted_files(folder: &str, payload: &Value) -> Vec<sonarr_webhook::DeletedFileView> {
    payload
        .get("deletedFiles")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| {
                    let relative = file.get("relativePath")?.as_str()?.to_owned();
                    Some(sonarr_webhook::DeletedFileView {
                        path: join_path(folder, &relative),
                        id: payload_id(file, "id")?,
                        relative_path: relative,
                        size: file.get("size")?.as_i64()?,
                        quality_id: payload_id(file, "qualityId")?,
                        release_group: file
                            .get("releaseGroup")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        scene_name: file
                            .get("sceneName")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        date_added: file
                            .get("addedAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        languages: Vec::new(),
                        media_info: None,
                        source_path: String::new(),
                        recycle_bin_path: String::new(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The Sonarr-shaped body for one delivery. `None` drops the delivery: a
/// movie download, or the download, show or episode file it points at is
/// gone.
async fn build_sonarr(state: &AppState, event: &str, payload: &Value) -> Option<Value> {
    let application_url = application_url(state);
    if event == "test" {
        return Some(sonarr_webhook::test_payload("Unseenarr", &application_url));
    }
    let download_id = payload_id(payload, "downloadId")?;
    let download = match db::downloads::find(&state.db, download_id).await {
        Ok(Some(download)) => download,
        Ok(None) => {
            tracing::warn!(
                download = download_id,
                "notification download is gone; dropped"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(%error, "could not load the notification download; dropped");
            return None;
        }
    };
    let Some(show_id) = download.show_id else {
        tracing::warn!("sonarr webhook kind cannot send a movie download; dropped");
        return None;
    };
    let show = match db::shows::find(&state.db, show_id).await {
        Ok(Some(show)) => show,
        Ok(None) => {
            tracing::warn!(show = show_id, "notification show is gone; dropped");
            return None;
        }
        Err(error) => {
            tracing::warn!(%error, "could not load the notification show; dropped");
            return None;
        }
    };
    let root_folder_path = match db::root_folders::find(&state.db, show.root_folder_id).await {
        Ok(folder) => folder.map(|folder| folder.path).unwrap_or_default(),
        Err(error) => {
            tracing::warn!(%error, "could not load the notification root folder; dropped");
            return None;
        }
    };
    let episodes = match db::shows::episodes_of_download(&state.db, download.id).await {
        Ok(episodes) if !episodes.is_empty() => episodes,
        Ok(_) => {
            tracing::warn!(
                download = download.id,
                "notification download has no episodes; dropped"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(%error, "could not load the notification episodes; dropped");
            return None;
        }
    };
    let views: Vec<EpisodeView> = episodes.iter().map(episode_view).collect();
    let series = SeriesView {
        id: show.id,
        tvdb_id: show.tvdb_id,
        tmdb_id: show.tmdb_id,
        imdb_id: show.imdb_id.clone(),
        title: show.title.clone(),
        original_title: show.original_title.clone(),
        sort_title: show.sort_title.clone(),
        year: show.year,
        overview: show.overview.clone(),
        runtime: show.runtime,
        status: show.status.clone(),
        series_type: show.series_type.clone(),
        network: show.network.clone(),
        poster_path: show.poster_path.clone(),
        season_folder: show.season_folder,
        root_folder_path,
        folder_name: show.folder_name.clone(),
        monitored: show.monitored,
        monitor_new_items: show.monitor_new_items.clone(),
        first_aired: None,
        last_aired: None,
        next_airing: None,
        previous_airing: None,
        original_language: None,
        added_at: show.added_at.clone(),
        aliases: Vec::new(),
        tags: Vec::new(),
        quality_profile_id: 0,
        seasons: Vec::new(),
    };
    let (client_name, client_kind) =
        download_client_parts(state, download.download_client_id).await;
    let indexer = indexer_name(state, download.indexer_id).await;
    let client = sonarr_webhook::DownloadClientInfo {
        name: client_name,
        kind: client_kind,
        client_download_id: (!download.client_download_id.is_empty())
            .then(|| download.client_download_id.clone()),
    };
    let formats = sonarr_webhook::CustomFormatInfo {
        custom_formats: Vec::new(),
        custom_format_score: download.custom_format_score,
    };
    let tag_names: Vec<String> = Vec::new();
    let context = sonarr_webhook::RequestContext {
        client: &client,
        tag_names: &tag_names,
        custom_format_info: &formats,
        instance_name: "Unseenarr",
        application_url: &application_url,
    };
    match event {
        "grabbed" => {
            let release = sonarr_webhook::ReleaseView {
                quality_id: download.quality_id,
                quality_version: 1,
                release_group: String::new(),
                release_title: download.release_title.clone(),
                indexer,
                size: download.size,
                custom_format_score: download.custom_format_score,
                custom_formats: Vec::new(),
                languages: Vec::new(),
                indexer_flags: Vec::new(),
            };
            Some(sonarr_webhook::grab_payload(
                &series, &views, &release, &context,
            ))
        }
        "imported" => {
            let files = match db::shows::files_of(&state.db, show_id).await {
                Ok(files) => files,
                Err(error) => {
                    tracing::warn!(%error, "could not load the notification files; dropped");
                    return None;
                }
            };
            let mut file_model = payload_file_id(payload)
                .and_then(|id| files.iter().find(|file| file.id == id).cloned());
            if file_model.is_none()
                && let Some(first) = episodes.first()
                && let Ok(covering) = db::shows::files_of_episode(&state.db, first.id).await
            {
                // The imported file was replaced before this delivery ran:
                // send the file the episode has now, as the movie path does.
                file_model = covering.into_iter().next();
            }
            let Some(file_model) = file_model else {
                tracing::warn!(show = show_id, "notification import has no file; dropped");
                return None;
            };
            // A Download payload lists the episodes the file covers, which
            // is one file of a pack, not the whole download.
            let file_episodes = db::shows::episodes_of_file(&state.db, file_model.id)
                .await
                .unwrap_or_default();
            let file_views: Vec<EpisodeView> = if file_episodes.is_empty() {
                views.clone()
            } else {
                file_episodes.iter().map(episode_view).collect()
            };
            let season = file_views
                .first()
                .map_or(0, |episode| episode.season_number);
            let file = episode_file_view(&file_model, season);
            let folder = if series.root_folder_path.is_empty() || series.folder_name.is_empty() {
                String::new()
            } else {
                join_path(&series.root_folder_path, &series.folder_name)
            };
            let release = sonarr_webhook::GrabbedReleaseView {
                release_title: download.release_title.clone(),
                indexer,
                size: download.size,
                indexer_flags: Vec::new(),
                release_type: if file_views.len() == 1 { 1 } else { 2 },
            };
            let is_upgrade = payload
                .get("isUpgrade")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let deleted = sonarr_deleted_files(&folder, payload);
            let deleted = if deleted.is_empty() {
                None
            } else {
                Some(deleted)
            };
            Some(sonarr_webhook::download_payload(
                &series,
                &file_views,
                &file,
                &release,
                is_upgrade,
                deleted,
                &context,
            ))
        }
        other => {
            tracing::warn!(
                event = other,
                "arr webhook kind cannot send this event; dropped"
            );
            None
        }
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
        RADARR_WEBHOOK => match build_radarr(state, &delivery.event, &delivery.payload).await {
            Some(payload) => match serde_json::to_value(payload) {
                Ok(body) => body,
                Err(error) => {
                    tracing::warn!(target = target.id, %error, "webhook payload failed to serialise; dropped");
                    drop_delivery(state, id).await;
                    return false;
                }
            },
            None => {
                drop_delivery(state, id).await;
                return false;
            }
        },
        SONARR_WEBHOOK => match build_sonarr(state, &delivery.event, &delivery.payload).await {
            Some(payload) => match serde_json::to_value(payload) {
                Ok(body) => body,
                Err(error) => {
                    tracing::warn!(target = target.id, %error, "webhook payload failed to serialise; dropped");
                    drop_delivery(state, id).await;
                    return false;
                }
            },
            None => {
                drop_delivery(state, id).await;
                return false;
            }
        },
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
    if attempts >= max_attempts(state).await {
        tracing::warn!(target = target.id, event = %delivery.event, %error, "notification dropped after its last attempt");
        drop_delivery(state, id).await;
    } else {
        let wait = retry_seconds(state)
            .await
            .saturating_mul(attempts.max(1) as u64);
        let next = db::notifications::later(wait);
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
        assert_eq!(
            discord_content("imported", &payload),
            "Imported Heat: disk full"
        );
        assert_eq!(
            discord_content("imported", &json!({ "movieTitle": "Heat" })),
            "Imported Heat"
        );
        assert_eq!(
            discord_content("failed", &payload),
            "Failed Heat: disk full"
        );
        assert_eq!(
            discord_content("failed", &json!({ "releaseTitle": "Heat.1995" })),
            "Failed Heat.1995"
        );
        assert_eq!(discord_content("failed", &json!({})), "Failed a movie");
        assert_eq!(
            discord_content(
                "seeding_stopped",
                &json!({ "showTitle": "Severance", "releaseTitle": "Severance.S02" })
            ),
            "Seeding stopped for Severance with an open seeding obligation"
        );
        assert_eq!(
            discord_content(
                "seeding_disappeared",
                &json!({ "movieTitle": "Heat", "releaseTitle": "Heat.1995" })
            ),
            "Seeding torrent disappeared for Heat with an open seeding obligation"
        );
        assert_eq!(discord_content("test", &json!({})), "Test notification");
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

    #[test]
    fn arr_kinds_reject_failed_but_other_kinds_allow_it() {
        let events = |list: &[&str]| list.iter().map(|e| (*e).to_owned()).collect::<Vec<_>>();
        for kind in [RADARR_WEBHOOK, SONARR_WEBHOOK] {
            assert_eq!(
                checked_kind_events(kind, &events(&["imported", "grabbed"])).unwrap(),
                ["grabbed", "imported"]
            );
            let error = checked_kind_events(kind, &events(&["grabbed", "failed"])).unwrap_err();
            assert_eq!(error.status, 422);
            assert_eq!(error.errors.len(), 1);
            assert_eq!(error.errors[0].field, "events");
            assert!(error.errors[0].message.contains("`failed`"), "{error:?}");
            assert!(error.errors[0].message.contains(kind), "{error:?}");
            // The request events are dropped for arr kinds too, so
            // selecting one is refused the same way.
            let error =
                checked_kind_events(kind, &events(&["grabbed", "request_created"])).unwrap_err();
            assert_eq!(error.status, 422);
            assert!(
                error.errors[0].message.contains("`request_created`"),
                "{error:?}"
            );
            assert!(error.errors[0].message.contains(kind), "{error:?}");
        }
        for kind in [WEBHOOK, DISCORD] {
            assert_eq!(
                checked_kind_events(kind, &events(&["failed"])).unwrap(),
                ["failed"]
            );
            assert_eq!(
                checked_kind_events(kind, &events(&["request_created", "request_fulfilled"]))
                    .unwrap(),
                ["request_created", "request_fulfilled"]
            );
        }
    }

    #[test]
    fn application_url_combines_origin_and_base_path() {
        assert_eq!(application_url_from(None, ""), "");
        assert_eq!(application_url_from(None, "/unseenarr"), "");
        assert_eq!(
            application_url_from(Some("https://unseenarr.example.com"), ""),
            "https://unseenarr.example.com"
        );
        assert_eq!(
            application_url_from(Some("https://unseenarr.example.com"), "/unseenarr"),
            "https://unseenarr.example.com/unseenarr"
        );
    }

    #[test]
    fn timing_settings_fall_back_and_clamp_to_supported_ranges() {
        assert_eq!(bounded_or(None, 3, 100), 3);
        assert_eq!(bounded_or(Some(5), 3, 100), 5);
        assert_eq!(bounded_or(Some(0), 3, 100), 1);
        assert_eq!(bounded_or(Some(-2), 3, 100), 1);
        assert_eq!(bounded_or(Some(101), 3, 100), 100);
    }
    #[test]
    fn join_path_keeps_absolute_file_paths() {
        assert_eq!(
            join_path("/media/tv", "/tv-4k/The Expanse/Season 1/uhd.mkv"),
            "/tv-4k/The Expanse/Season 1/uhd.mkv"
        );
        assert_eq!(
            join_path("/media/tv", r"D:\tv\The Expanse\Season 1\uhd.mkv"),
            r"D:\tv\The Expanse\Season 1\uhd.mkv"
        );
        assert_eq!(
            join_path("/media/tv", r"\\server\share\Show\a.mkv"),
            r"\\server\share\Show\a.mkv"
        );
        assert_eq!(
            join_path("/media/tv", "The Expanse/Season 1/uhd.mkv"),
            "/media/tv/The Expanse/Season 1/uhd.mkv"
        );
    }
}
