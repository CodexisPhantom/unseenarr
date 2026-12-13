//! Native requests (docs/04-database.md, "Request tables", ADR 0013,
//! issue #395): the expiry task. The request endpoints that create and
//! decide requests come in #396; this module only moves due `pending`
//! requests to `expired` and audits each move as the system.

use serde_json::json;

use crate::AppState;
use crate::audit::{Actor, ClientIp, Event, record};

/// The name of the expiry task in `scheduled_tasks`.
pub const EXPIRE_TASK: &str = "requests.expire";
/// Setting for the expiry interval (`docs/10-configuration.md`).
pub const EXPIRE_INTERVAL_KEY: &str = "tasks.requests_expire_interval_hours";
/// Default expiry interval, in hours.
pub const DEFAULT_EXPIRE_HOURS: u64 = 24;

/// Expires every due `pending` request and writes one `request.expired`
/// audit row per request, with the system as the actor
/// (docs/11-security.md, "Audit log").
pub(crate) async fn expire_requests(state: &AppState) -> Result<Option<u64>, String> {
    let expired = db::requests::expire_due(&state.db, &db::now())
        .await
        .map_err(|error| error.to_string())?;
    if expired.is_empty() {
        return Ok(None);
    }
    let actor = Actor::unknown("system");
    let ip = ClientIp::default();
    for row in &expired {
        let event = Event::new("request.expired")
            .target("request", row.id)
            .data(json!({ "libraryId": row.library_id, "state": "expired" }));
        record(state, &actor, &ip, event).await;
    }
    tracing::info!(count = expired.len(), "requests expired");
    Ok(None)
}
