//! Approval of mutating AI tool calls (ADR 0015, docs/05-api.md, issue
//! #524). A call is stored with the exact arguments the model sent and does
//! not run until a person approves it. Approval reloads the approver's live
//! permissions and runs the backing API route with the caller attached.

use ai::ToolCall;
use axum::Json;
use axum::extract::{Path, State};
use db::ai_approvals as store;
use db::entities::ai_approvals;
use serde::Serialize;
use serde_json::{Value, json};
use tools::{Risk, ToolDef, ToolError, ToolExecutor, catalog};
use unseenarr_core::permission::Permission;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{AiChat, AiManage, Caller, Require};
use crate::audit::{Actor, ClientIp, Event as AuditEvent, record};
use crate::error::Problem;

/// One approval as the API returns it.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    id: i32,
    thread_id: i32,
    /// The owner of the thread the call belongs to.
    user_id: String,
    tool: String,
    /// The exact arguments the model sent.
    #[schema(value_type = Object)]
    arguments: Value,
    /// `pending`, `approved`, `denied` or `expired`.
    status: String,
    created_at: String,
    expires_at: String,
    decided_at: Option<String>,
    decided_by: Option<String>,
    /// A safe message when an approved call failed or was refused.
    error: Option<String>,
}

impl Approval {
    fn new(row: ai_approvals::Model, user_id: String) -> Self {
        Self {
            id: row.id,
            thread_id: row.thread_id,
            user_id,
            tool: row.tool,
            arguments: row.arguments,
            status: row.status,
            created_at: row.created_at,
            expires_at: row.expires_at,
            decided_at: row.decided_at,
            decided_by: row.decided_by,
            error: row.error,
        }
    }
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "AI approvals");
    Problem::internal()
}

fn approval_expired() -> Problem {
    let mut problem = Problem::conflict(
        "approval_expired",
        "The approval expired after 24 hours and cannot run",
    );
    problem.detail = Some("Ask the assistant to make the call again.".to_owned());
    problem
}

fn approval_not_pending(row: &ai_approvals::Model) -> Problem {
    if row.status == store::STATUS_EXPIRED {
        return approval_expired();
    }
    Problem::conflict("approval_not_pending", "The approval was already decided")
}

/// Stores a mutating tool call as pending and returns the result the model
/// sees. Only the exact arguments are stored; nothing runs here.
pub(crate) async fn request_approval(
    state: &AppState,
    thread_id: i32,
    caller: &Caller,
    call: &ToolCall,
) -> Result<Value, ToolError> {
    let tool = catalog()
        .get(&call.name)
        .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?;
    if !tool.risk.requires_approval() {
        return Err(ToolError::InvalidArguments(
            "tool does not need approval".to_owned(),
        ));
    }
    if let Some(permission) = tool.permission
        && !caller.has(permission)
    {
        return Err(ToolError::Forbidden);
    }
    crate::tools::validate_arguments(&call.name, &call.arguments)?;
    let row = store::create_pending(&state.db, thread_id, &call.name, call.arguments.clone())
        .await
        .map_err(|error| {
            tracing::error!(%error, thread_id, tool = %call.name, "failed to store approval request");
            ToolError::Failed("could not store the approval request".to_owned())
        })?;
    Ok(json!({
        "status": "pending_approval",
        "approvalId": row.id,
        "expiresAt": row.expires_at,
        "message": "The action has not run. It waits for a person to approve it.",
    }))
}

/// Pending and decided approvals of one owned thread.
#[utoipa::path(
    get,
    path = "/api/v1/ai/threads/{id}/approvals",
    tag = "ai",
    params(("id" = i32, Path, description = "AI chat thread id")),
    responses(
        (status = 200, description = "The thread's approvals, newest first", body = Vec<Approval>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such thread for this caller", body = Problem),
    )
)]
pub async fn list_thread_approvals(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<Vec<Approval>>, Problem> {
    let caller = caller.into_caller();
    let thread = db::ai_chat::find_thread_for_user(&state.db, id, caller.user_id())
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    store::expire_overdue(&state.db, &db::now())
        .await
        .map_err(failed)?;
    let rows = store::list_for_thread(&state.db, thread.id)
        .await
        .map_err(failed)?;
    Ok(Json(
        rows.into_iter()
            .map(|row| Approval::new(row, thread.user_id.clone()))
            .collect(),
    ))
}

/// Pending approvals across all users for an AI manager.
#[utoipa::path(
    get,
    path = "/api/v1/ai/approvals",
    tag = "ai",
    responses(
        (status = 200, description = "Every pending approval, newest first", body = Vec<Approval>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_pending_approvals(
    _caller: Require<AiManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Approval>>, Problem> {
    store::expire_overdue(&state.db, &db::now())
        .await
        .map_err(failed)?;
    let rows = store::list_pending(&state.db).await.map_err(failed)?;
    let mut approvals = Vec::with_capacity(rows.len());
    for row in rows {
        let thread = db::ai_chat::find_thread(&state.db, row.thread_id)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("approval without a thread"))?;
        approvals.push(Approval::new(row, thread.user_id));
    }
    Ok(Json(approvals))
}

async fn load_owned(
    state: &AppState,
    id: i32,
    user_id: &str,
) -> Result<(ai_approvals::Model, db::entities::ai_threads::Model), Problem> {
    let row = store::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let thread = db::ai_chat::find_thread_for_user(&state.db, row.thread_id, user_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    Ok((row, thread))
}

async fn audit_decision(
    state: &AppState,
    caller: &Caller,
    ip: &ClientIp,
    action: &'static str,
    row: &ai_approvals::Model,
    outcome: &str,
    error: Option<&str>,
) {
    let mut data = json!({
        "tool": row.tool,
        "approvalId": row.id,
        "outcome": outcome,
    });
    if let Some(error) = error {
        data["error"] = json!(error);
    }
    let event = AuditEvent::new(action)
        .target("ai_thread", row.thread_id)
        .data(data);
    let actor = Actor::of(state, caller).await;
    record(state, &actor, ip, event).await;
}

fn tool_error_label(error: &ToolError) -> &'static str {
    match error {
        ToolError::UnknownTool(_) => "unknown tool",
        ToolError::Forbidden => "permission denied",
        ToolError::NotFound => "not found",
        ToolError::InvalidArguments(_) => "invalid arguments",
        ToolError::Failed(_) => "the tool failed",
    }
}

fn tool_failure(error: &ToolError, tool: &ToolDef) -> Problem {
    match error {
        ToolError::UnknownTool(_) => Problem::not_found(),
        ToolError::Forbidden => {
            Problem::forbidden(tool.permission.unwrap_or(Permission::LibraryEdit))
        }
        ToolError::NotFound => Problem::not_found(),
        ToolError::InvalidArguments(_) => {
            Problem::validation("arguments", "the stored tool arguments are invalid")
        }
        ToolError::Failed(message) => {
            tracing::warn!(%message, tool = tool.name, "approved tool call failed");
            Problem::conflict("ai_tool_failed", "The approved tool call failed")
        }
    }
}

/// Approves a pending call after reloading the approver's live permissions,
/// then runs the tool through the API router. A denied or expired call never
/// runs.
#[utoipa::path(
    post,
    path = "/api/v1/ai/approvals/{id}/approve",
    tag = "ai",
    params(("id" = i32, Path, description = "Approval id")),
    responses(
        (status = 200, description = "The approved call", body = Approval),
        (status = 403, description = "Permission denied, or the approver lost the tool's permission", body = Problem),
        (status = 404, description = "No such approval for this caller", body = Problem),
        (status = 409, description = "The approval was already decided, expired, or the tool failed", body = Problem),
        (status = 422, description = "The stored arguments are invalid", body = Problem),
    )
)]
pub async fn approve_approval(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<Json<Approval>, Problem> {
    let caller = caller.into_caller();
    let (row, thread) = load_owned(&state, id, caller.user_id()).await?;
    if row.status != store::STATUS_PENDING {
        return Err(approval_not_pending(&row));
    }
    let now = db::now();
    if row.expires_at.as_str() <= now.as_str() {
        let claim = store::claim(
            &state.db,
            id,
            store::STATUS_APPROVED,
            caller.user_id(),
            &now,
        )
        .await
        .map_err(failed)?;
        return match claim {
            store::Claim::Expired(row) => {
                audit_decision(
                    &state,
                    &caller,
                    &ip,
                    "ai.tool_denied",
                    &row,
                    "expired",
                    None,
                )
                .await;
                Err(approval_expired())
            }
            store::Claim::NotPending(row) => Err(approval_not_pending(&row)),
            store::Claim::NotFound => Err(Problem::not_found()),
            store::Claim::Claimed(_) => Err(Problem::internal()),
        };
    }

    let Some(fresh) = crate::ai_chat::refreshed_caller(&state, &caller).await else {
        audit_decision(
            &state,
            &caller,
            &ip,
            "ai.tool_denied",
            &row,
            "denied",
            Some("permission denied"),
        )
        .await;
        return Err(Problem::forbidden(Permission::AiChat));
    };
    let Some(tool) = catalog().get(&row.tool) else {
        audit_decision(
            &state,
            &caller,
            &ip,
            "ai.tool_denied",
            &row,
            "denied",
            Some("unknown tool"),
        )
        .await;
        return Err(Problem::not_found());
    };
    if !matches!(tool.risk, Risk::Mutate | Risk::Destructive) {
        return Err(Problem::conflict(
            "approval_not_required",
            "The tool does not need approval",
        ));
    }
    if let Some(permission) = tool.permission
        && !fresh.has(permission)
    {
        return refuse_permission(&state, &caller, &ip, id, permission).await;
    }

    let claim = store::claim(
        &state.db,
        id,
        store::STATUS_APPROVED,
        caller.user_id(),
        &db::now(),
    )
    .await
    .map_err(failed)?;
    let row = match claim {
        store::Claim::Claimed(row) => row,
        store::Claim::Expired(row) | store::Claim::NotPending(row) => {
            if row.status == store::STATUS_EXPIRED {
                audit_decision(
                    &state,
                    &caller,
                    &ip,
                    "ai.tool_denied",
                    &row,
                    "expired",
                    None,
                )
                .await;
                return Err(approval_expired());
            }
            return Err(approval_not_pending(&row));
        }
        store::Claim::NotFound => return Err(Problem::not_found()),
    };

    let agent = fresh.with_agent("assistant");
    let executor = crate::tools::ApiToolExecutor::new(state.clone());
    match executor
        .execute(&row.tool, row.arguments.clone(), &agent)
        .await
    {
        Ok(_) => {
            audit_decision(&state, &caller, &ip, "ai.tool_approved", &row, "ok", None).await;
            Ok(Json(Approval::new(row, thread.user_id)))
        }
        Err(ToolError::Forbidden) => {
            let permission = tool.permission.unwrap_or(Permission::LibraryEdit);
            let row = store::finish(
                &state.db,
                id,
                store::STATUS_DENIED,
                Some("permission denied"),
            )
            .await
            .map_err(failed)?
            .unwrap_or(row);
            audit_decision(
                &state,
                &caller,
                &ip,
                "ai.tool_denied",
                &row,
                "denied",
                Some("permission denied"),
            )
            .await;
            Err(Problem::forbidden(permission))
        }
        Err(error) => {
            let label = tool_error_label(&error);
            let row = store::finish(&state.db, id, store::STATUS_APPROVED, Some(label))
                .await
                .map_err(failed)?
                .unwrap_or(row);
            audit_decision(
                &state,
                &caller,
                &ip,
                "ai.tool_approved",
                &row,
                "failed",
                Some(label),
            )
            .await;
            Err(tool_failure(&error, tool))
        }
    }
}

async fn refuse_permission(
    state: &AppState,
    caller: &Caller,
    ip: &ClientIp,
    id: i32,
    permission: Permission,
) -> Result<Json<Approval>, Problem> {
    let reason = format!("missing permission `{permission}`");
    let claim = store::claim(
        &state.db,
        id,
        store::STATUS_DENIED,
        caller.user_id(),
        &db::now(),
    )
    .await
    .map_err(failed)?;
    match claim {
        store::Claim::Claimed(row) => {
            let row = store::finish(&state.db, id, store::STATUS_DENIED, Some(&reason))
                .await
                .map_err(failed)?
                .unwrap_or(row);
            audit_decision(
                state,
                caller,
                ip,
                "ai.tool_denied",
                &row,
                "denied",
                Some(&reason),
            )
            .await;
            Err(Problem::forbidden(permission))
        }
        store::Claim::Expired(row) => {
            audit_decision(state, caller, ip, "ai.tool_denied", &row, "expired", None).await;
            Err(approval_expired())
        }
        store::Claim::NotPending(row) => Err(approval_not_pending(&row)),
        store::Claim::NotFound => Err(Problem::not_found()),
    }
}

/// Denies a pending call. A denied call never runs.
#[utoipa::path(
    post,
    path = "/api/v1/ai/approvals/{id}/deny",
    tag = "ai",
    params(("id" = i32, Path, description = "Approval id")),
    responses(
        (status = 200, description = "The denied call", body = Approval),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such approval for this caller", body = Problem),
        (status = 409, description = "The approval was already decided or expired", body = Problem),
    )
)]
pub async fn deny_approval(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<Json<Approval>, Problem> {
    let caller = caller.into_caller();
    let (row, thread) = load_owned(&state, id, caller.user_id()).await?;
    if row.status != store::STATUS_PENDING {
        return Err(approval_not_pending(&row));
    }
    let claim = store::claim(
        &state.db,
        id,
        store::STATUS_DENIED,
        caller.user_id(),
        &db::now(),
    )
    .await
    .map_err(failed)?;
    let row = match claim {
        store::Claim::Claimed(row) => row,
        store::Claim::Expired(row) | store::Claim::NotPending(row) => {
            if row.status == store::STATUS_EXPIRED {
                audit_decision(
                    &state,
                    &caller,
                    &ip,
                    "ai.tool_denied",
                    &row,
                    "expired",
                    None,
                )
                .await;
                return Err(approval_expired());
            }
            return Err(approval_not_pending(&row));
        }
        store::Claim::NotFound => return Err(Problem::not_found()),
    };
    audit_decision(&state, &caller, &ip, "ai.tool_denied", &row, "denied", None).await;
    Ok(Json(Approval::new(row, thread.user_id)))
}
