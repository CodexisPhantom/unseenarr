//! AI chat threads and streaming (ADR 0015, docs/04-database.md,
//! docs/05-api.md, #522). Threads belong to one user. A queued turn runs in a
//! background task, stores every part, and wakes the stream followers; a
//! dropped stream reconnects with `?after=<seq>` and replays what it missed.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai::{
    BudgetLimit, BudgetReservation, ChatMessage, LoopError, Message, Provider, ReserveOutcome,
    Role, TokenUsage, ToolOutcome, TurnOptions, TurnSession, run_tool_loop,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use db::entities::{ai_messages, ai_threads};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use unseenarr_core::permission::{EffectivePermissions, Permission};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{AiChat, Caller, Require};
use crate::audit::{Actor, ClientIp, Event as AuditEvent, record};
use crate::error::Problem;
use crate::events::AppEvent;
use crate::shutdown::ShutdownToken;
use crate::stream_access::{CHECK_INTERVAL, LiveAccess};

/// Longest accepted user message, in characters.
const MAX_CONTENT_CHARS: usize = 16_000;
/// Longest derived thread title, in characters.
const MAX_TITLE_CHARS: usize = 60;
/// How many stored parts one replay query reads.
const REPLAY_BATCH: u64 = 200;

/// A wake signal for stream followers: `thread_id` got a new part or closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatSignal {
    pub thread_id: i32,
    pub closed: bool,
}

/// Broadcast bus telling open chat streams to read the thread again.
#[derive(Clone)]
pub struct ChatBus {
    tx: broadcast::Sender<ChatSignal>,
}

impl Default for ChatBus {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatBus {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { tx }
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ChatSignal> {
        self.tx.subscribe()
    }

    pub fn notify(&self, thread_id: i32) {
        let _ = self.tx.send(ChatSignal {
            thread_id,
            closed: false,
        });
    }

    pub fn close(&self, thread_id: i32) {
        let _ = self.tx.send(ChatSignal {
            thread_id,
            closed: true,
        });
    }
}

/// One thread with a turn in flight, guarded so dropping the guard releases it.
#[derive(Clone, Default)]
pub struct TurnSet {
    active: Arc<Mutex<HashSet<i32>>>,
    tasks: TaskTracker,
}

pub struct TurnGuard {
    active: Arc<Mutex<HashSet<i32>>>,
    thread_id: i32,
}

impl TurnSet {
    /// Marks `thread_id` busy, or returns `None` when a turn is already running.
    #[must_use]
    pub fn try_start(&self, thread_id: i32) -> Option<TurnGuard> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !active.insert(thread_id) {
            return None;
        }
        Some(TurnGuard {
            active: Arc::clone(&self.active),
            thread_id,
        })
    }

    /// Whether a turn is running for `thread_id` right now.
    #[must_use]
    pub fn is_active(&self, thread_id: i32) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&thread_id)
    }

    /// Tracks a turn task so shutdown can wait for it to record its result.
    pub fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.tasks.spawn(future);
    }

    /// Waits for every tracked turn after shutdown has been requested.
    pub async fn drain(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        active.remove(&self.thread_id);
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    id: i32,
    title: String,
    provider_id: Option<i32>,
    created_at: String,
    updated_at: String,
}

impl From<ai_threads::Model> for ThreadSummary {
    fn from(row: ai_threads::Model) -> Self {
        Self {
            id: row.id,
            title: row.title,
            provider_id: row.provider_id,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// One message part as the stream sends it and as a queued message answers.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MessagePart {
    seq: i64,
    /// `user` or `assistant`.
    role: String,
    /// `message`, `delta`, `done` or `error`.
    kind: String,
    content: String,
    created_at: String,
}

impl From<ai_messages::Model> for MessagePart {
    fn from(row: ai_messages::Model) -> Self {
        Self {
            seq: row.seq,
            role: row.role,
            kind: row.kind,
            content: row.content,
            created_at: row.created_at,
        }
    }
}

impl From<&ai_messages::Model> for MessagePart {
    fn from(row: &ai_messages::Model) -> Self {
        Self {
            seq: row.seq,
            role: row.role.clone(),
            kind: row.kind.clone(),
            content: row.content.clone(),
            created_at: row.created_at.clone(),
        }
    }
}

/// One assembled message in a thread history.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadMessage {
    role: String,
    content: String,
    /// `complete`, `streaming` or `error`.
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    created_at: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDetail {
    id: i32,
    title: String,
    provider_id: Option<i32>,
    created_at: String,
    updated_at: String,
    /// Highest stored part sequence, or 0 for a new thread.
    last_seq: i64,
    /// Whether a turn is running for this thread right now.
    in_progress: bool,
    messages: Vec<ThreadMessage>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewThread {
    /// Defaults to `New chat`.
    title: Option<String>,
    /// The provider to use; absent uses the first enabled one.
    provider_id: Option<i32>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewMessage {
    content: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPatch {
    title: String,
}

/// Query of `GET /api/v1/ai/threads/{id}/stream`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct StreamQuery {
    /// Return parts with a sequence greater than this. Defaults to 0.
    after: Option<i64>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "AI chat");
    Problem::internal()
}

async fn load_owned(
    state: &AppState,
    id: i32,
    user_id: &str,
) -> Result<ai_threads::Model, Problem> {
    db::ai_chat::find_thread_for_user(&state.db, id, user_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

fn checked_title(title: Option<&str>) -> Result<String, Problem> {
    let trimmed = title.unwrap_or(db::ai_chat::DEFAULT_TITLE).trim();
    if trimmed.is_empty() {
        return Ok(db::ai_chat::DEFAULT_TITLE.to_owned());
    }
    checked_nonempty_title(trimmed)
}

fn checked_nonempty_title(title: &str) -> Result<String, Problem> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(Problem::validation("title", "must not be empty"));
    }
    if trimmed.chars().count() > 120 {
        return Err(Problem::validation(
            "title",
            "must be at most 120 characters",
        ));
    }
    Ok(trimmed.to_owned())
}

fn checked_content(content: &str) -> Result<String, Problem> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(Problem::validation("content", "must not be empty"));
    }
    if trimmed.chars().count() > MAX_CONTENT_CHARS {
        return Err(Problem::validation(
            "content",
            "must be at most 16000 characters",
        ));
    }
    Ok(trimmed.to_owned())
}

fn auto_title(content: &str) -> String {
    let first = content.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return db::ai_chat::DEFAULT_TITLE.to_owned();
    }
    let mut title = String::new();
    for (count, character) in first.chars().enumerate() {
        if count >= MAX_TITLE_CHARS {
            title.push('…');
            break;
        }
        title.push(character);
    }
    title
}

fn mark_interrupted(message: &mut ThreadMessage) {
    message.state = "error".to_owned();
    message.error = Some(db::ai_chat::INTERRUPTED_REPLY.to_owned());
}

/// Assembles stored parts into the logical messages a history view shows.
pub(crate) fn assemble_messages(
    parts: &[ai_messages::Model],
    turn_active: bool,
) -> Vec<ThreadMessage> {
    let mut messages: Vec<ThreadMessage> = Vec::new();
    let mut assistant: Option<usize> = None;
    for part in parts {
        match (part.role.as_str(), part.kind.as_str()) {
            (db::ai_chat::ROLE_USER, db::ai_chat::KIND_MESSAGE) => {
                if let Some(index) = assistant.take() {
                    mark_interrupted(&mut messages[index]);
                }
                messages.push(ThreadMessage {
                    role: part.role.clone(),
                    content: part.content.clone(),
                    state: "complete".to_owned(),
                    error: None,
                    created_at: part.created_at.clone(),
                });
            }
            (db::ai_chat::ROLE_ASSISTANT, db::ai_chat::KIND_DELTA) => {
                if let Some(index) = assistant {
                    messages[index].content.push_str(&part.content);
                } else {
                    let index = messages.len();
                    messages.push(ThreadMessage {
                        role: part.role.clone(),
                        content: part.content.clone(),
                        state: "streaming".to_owned(),
                        error: None,
                        created_at: part.created_at.clone(),
                    });
                    assistant = Some(index);
                }
            }
            (db::ai_chat::ROLE_ASSISTANT, db::ai_chat::KIND_DONE) => {
                if let Some(index) = assistant.take() {
                    messages[index].state = "complete".to_owned();
                } else {
                    messages.push(ThreadMessage {
                        role: db::ai_chat::ROLE_ASSISTANT.to_owned(),
                        content: String::new(),
                        state: "complete".to_owned(),
                        error: None,
                        created_at: part.created_at.clone(),
                    });
                }
            }
            (db::ai_chat::ROLE_ASSISTANT, db::ai_chat::KIND_ERROR) => {
                if let Some(index) = assistant.take() {
                    messages[index].state = "error".to_owned();
                    messages[index].error = Some(part.content.clone());
                } else {
                    messages.push(ThreadMessage {
                        role: db::ai_chat::ROLE_ASSISTANT.to_owned(),
                        content: String::new(),
                        state: "error".to_owned(),
                        error: Some(part.content.clone()),
                        created_at: part.created_at.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    if let Some(index) = assistant
        && !turn_active
    {
        mark_interrupted(&mut messages[index]);
    }
    messages
}

/// Turns stored parts into provider messages: each user message and each
/// completed (or orphaned partial) assistant reply becomes one message.
pub(crate) fn conversation(parts: &[ai_messages::Model]) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    let mut assistant = String::new();
    let mut has_assistant = false;
    for part in parts {
        match (part.role.as_str(), part.kind.as_str()) {
            (db::ai_chat::ROLE_USER, db::ai_chat::KIND_MESSAGE) => {
                if has_assistant {
                    if !assistant.is_empty() {
                        messages.push(ChatMessage {
                            role: Role::Assistant,
                            content: std::mem::take(&mut assistant),
                        });
                    }
                    assistant.clear();
                    has_assistant = false;
                }
                messages.push(ChatMessage::user(part.content.clone()));
            }
            (db::ai_chat::ROLE_ASSISTANT, db::ai_chat::KIND_DELTA) => {
                assistant.push_str(&part.content);
                has_assistant = true;
            }
            (db::ai_chat::ROLE_ASSISTANT, db::ai_chat::KIND_DONE) => {
                if has_assistant {
                    if !assistant.is_empty() {
                        messages.push(ChatMessage {
                            role: Role::Assistant,
                            content: std::mem::take(&mut assistant),
                        });
                    }
                    assistant.clear();
                    has_assistant = false;
                }
            }
            (db::ai_chat::ROLE_ASSISTANT, db::ai_chat::KIND_ERROR) => {
                assistant.clear();
                has_assistant = false;
            }
            _ => {}
        }
    }
    if has_assistant && !assistant.is_empty() {
        messages.push(ChatMessage {
            role: Role::Assistant,
            content: assistant,
        });
    }
    messages
}

fn provider_unavailable(detail: &str) -> Problem {
    let mut problem = Problem::conflict("ai_provider_unavailable", "No AI provider is available");
    problem.detail = Some(detail.to_owned());
    problem
}

async fn provider_for_thread(
    state: &AppState,
    thread: &ai_threads::Model,
) -> Result<db::entities::ai_providers::Model, Problem> {
    let model = match thread.provider_id {
        Some(id) => db::ai_providers::find(&state.db, id)
            .await
            .map_err(failed)?
            .ok_or_else(|| provider_unavailable("The chosen AI provider no longer exists"))?,
        None => db::ai_providers::list(&state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .find(|provider| provider.enabled)
            .ok_or_else(|| provider_unavailable("No enabled AI provider is configured"))?,
    };
    if !model.enabled {
        return Err(provider_unavailable("The AI provider is disabled"));
    }
    Ok(model)
}

/// Every thread owned by the caller, most recently updated first.
#[utoipa::path(
    get,
    path = "/api/v1/ai/threads",
    tag = "ai",
    responses(
        (status = 200, description = "The caller's AI chat threads", body = Vec<ThreadSummary>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_threads(
    caller: Require<AiChat>,
    State(state): State<AppState>,
) -> Result<Json<Vec<ThreadSummary>>, Problem> {
    let rows = db::ai_chat::list_threads(&state.db, caller.user_id())
        .await
        .map_err(failed)?;
    Ok(Json(rows.into_iter().map(ThreadSummary::from).collect()))
}

/// Starts a new thread owned by the caller.
#[utoipa::path(
    post,
    path = "/api/v1/ai/threads",
    tag = "ai",
    request_body = NewThread,
    responses(
        (status = 201, description = "The new thread", body = ThreadSummary),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_thread(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    Json(body): Json<NewThread>,
) -> Result<(StatusCode, Json<ThreadSummary>), Problem> {
    let title = checked_title(body.title.as_deref())?;
    if let Some(provider_id) = body.provider_id
        && db::ai_providers::find(&state.db, provider_id)
            .await
            .map_err(failed)?
            .is_none()
    {
        return Err(Problem::validation("providerId", "does not exist"));
    }
    let created = db::ai_chat::create_thread(&state.db, caller.user_id(), &title, body.provider_id)
        .await
        .map_err(failed)?;
    Ok((StatusCode::CREATED, Json(ThreadSummary::from(created))))
}

/// Samples whether a turn is active before loading the thread's parts. A
/// turn drops its guard only after storing its terminal part, so reading the
/// flag first keeps `false` from pairing with a snapshot that predates that
/// part and looks like an interrupted reply.
async fn load_thread_parts<F, E>(
    turns: &TurnSet,
    thread_id: i32,
    load_parts: F,
) -> Result<(Vec<ai_messages::Model>, bool), E>
where
    F: Future<Output = Result<Vec<ai_messages::Model>, E>>,
{
    let in_progress = turns.is_active(thread_id);
    let parts = load_parts.await?;
    Ok((parts, in_progress))
}

/// One owned thread with its assembled message history.
#[utoipa::path(
    get,
    path = "/api/v1/ai/threads/{id}",
    tag = "ai",
    params(("id" = i32, Path, description = "AI chat thread id")),
    responses(
        (status = 200, description = "The thread and its messages", body = ThreadDetail),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such thread for this caller", body = Problem),
    )
)]
pub async fn get_thread(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<ThreadDetail>, Problem> {
    let thread = load_owned(&state, id, caller.user_id()).await?;
    let (parts, in_progress) = load_thread_parts(
        &state.ai_turns,
        thread.id,
        db::ai_chat::parts(&state.db, thread.id),
    )
    .await
    .map_err(failed)?;
    let last_seq = parts.iter().map(|part| part.seq).max().unwrap_or(0);
    let messages = assemble_messages(&parts, in_progress);
    Ok(Json(ThreadDetail {
        id: thread.id,
        title: thread.title,
        provider_id: thread.provider_id,
        created_at: thread.created_at,
        updated_at: thread.updated_at,
        last_seq,
        in_progress,
        messages,
    }))
}

/// Renames an owned thread.
#[utoipa::path(
    patch,
    path = "/api/v1/ai/threads/{id}",
    tag = "ai",
    params(("id" = i32, Path, description = "AI chat thread id")),
    request_body = ThreadPatch,
    responses(
        (status = 200, description = "The changed thread", body = ThreadSummary),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such thread for this caller", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_thread(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Json(body): Json<ThreadPatch>,
) -> Result<Json<ThreadSummary>, Problem> {
    let title = checked_nonempty_title(&body.title)?;
    let updated = db::ai_chat::update_title(&state.db, id, caller.user_id(), &title)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    Ok(Json(ThreadSummary::from(updated)))
}

/// Deletes an owned thread and its messages.
#[utoipa::path(
    delete,
    path = "/api/v1/ai/threads/{id}",
    tag = "ai",
    params(("id" = i32, Path, description = "AI chat thread id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such thread for this caller", body = Problem),
    )
)]
pub async fn delete_thread(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let deleted = db::ai_chat::delete_thread(&state.db, id, caller.user_id())
        .await
        .map_err(failed)?;
    if !deleted {
        return Err(Problem::not_found());
    }
    state.ai_chat.close(id);
    Ok(StatusCode::NO_CONTENT)
}

/// Stores a user message and queues a turn in a background worker. Answers
/// 202 with the stored part; the reply arrives on the thread stream.
#[utoipa::path(
    post,
    path = "/api/v1/ai/threads/{id}/messages",
    tag = "ai",
    params(("id" = i32, Path, description = "AI chat thread id")),
    request_body = NewMessage,
    responses(
        (status = 202, description = "The turn is queued", body = MessagePart),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such thread for this caller", body = Problem),
        (status = 409, description = "A turn is running, or no provider is available", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn post_message(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<NewMessage>,
) -> Result<(StatusCode, Json<MessagePart>), Problem> {
    let thread = load_owned(&state, id, caller.user_id()).await?;
    let content = checked_content(&body.content)?;
    let provider_model = provider_for_thread(&state, &thread).await?;
    let (provider, provider_key) = crate::ai_providers::build_provider(&state, &provider_model)?;
    let worker_caller = caller.clone().into_caller();
    let Some(guard) = state.ai_turns.try_start(thread.id) else {
        return Err(Problem::conflict(
            "turn_in_progress",
            "A reply is already being generated for this thread",
        ));
    };
    if db::ai_chat::close_orphaned_turn(&state.db, thread.id)
        .await
        .map_err(failed)?
    {
        state.ai_chat.notify(thread.id);
    }
    let part = db::ai_chat::append_part(
        &state.db,
        thread.id,
        db::ai_chat::ROLE_USER,
        db::ai_chat::KIND_MESSAGE,
        &content,
    )
    .await
    .map_err(failed)?
    .ok_or_else(Problem::not_found)?;
    if part.seq == 1 && thread.title == db::ai_chat::DEFAULT_TITLE {
        let title = auto_title(&content);
        if let Err(error) =
            db::ai_chat::update_title(&state.db, thread.id, caller.user_id(), &title).await
        {
            tracing::warn!(%error, thread = thread.id, "could not set an automatic chat title");
        }
    }
    state.ai_chat.notify(thread.id);
    spawn_turn(
        state.clone(),
        thread.id,
        provider,
        guard,
        worker_caller,
        provider_key,
        ip,
    );
    Ok((StatusCode::ACCEPTED, Json(MessagePart::from(part))))
}

/// Replays stored parts after `after` and then follows the thread live.
#[utoipa::path(
    get,
    path = "/api/v1/ai/threads/{id}/stream",
    tag = "ai",
    params(
        ("id" = i32, Path, description = "AI chat thread id"),
        StreamQuery,
    ),
    responses(
        (
            status = 200,
            description = "Server-sent parts of the thread; each `part` event carries seq, role, kind, content and createdAt",
            content_type = "text/event-stream",
            body = String,
        ),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such thread for this caller", body = Problem),
    )
)]
pub async fn stream_thread(
    caller: Require<AiChat>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Query(query): Query<StreamQuery>,
) -> Result<Response, Problem> {
    let _thread = load_owned(&state, id, caller.user_id()).await?;
    let after = query.after.unwrap_or(0).max(0);
    // Subscribe before reading so a part written between replay and waiting
    // cannot be missed.
    let receiver = state.ai_chat.subscribe();
    let events = state.events.subscribe();
    let access = LiveAccess::new(
        state.db.clone(),
        state.policy.clone(),
        caller.user_id().to_owned(),
        caller.api_key(),
        caller.session_id().map(str::to_owned),
    );
    let stream = thread_stream(
        state.db.clone(),
        state.shutdown.clone(),
        id,
        after,
        receiver,
        events,
        access,
    );
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

struct StreamCursor {
    db: db::DatabaseConnection,
    shutdown: ShutdownToken,
    thread_id: i32,
    last_seq: i64,
    receiver: broadcast::Receiver<ChatSignal>,
    events: broadcast::Receiver<AppEvent>,
    access: LiveAccess,
    next_check: Instant,
    pending: VecDeque<ai_messages::Model>,
}

fn thread_stream(
    db: db::DatabaseConnection,
    shutdown: ShutdownToken,
    thread_id: i32,
    after: i64,
    receiver: broadcast::Receiver<ChatSignal>,
    events: broadcast::Receiver<AppEvent>,
    access: LiveAccess,
) -> impl Stream<Item = Result<Event, Infallible>> + use<> {
    let cursor = StreamCursor {
        db,
        shutdown,
        thread_id,
        last_seq: after,
        receiver,
        events,
        access,
        next_check: Instant::now() + CHECK_INTERVAL,
        pending: VecDeque::new(),
    };
    stream::unfold(cursor, |mut cursor| async move {
        loop {
            if cursor.shutdown.is_cancelled() {
                return None;
            }
            if Instant::now() >= cursor.next_check {
                cursor.next_check = Instant::now() + CHECK_INTERVAL;
                if cursor.access.revoked_now().await
                    || !cursor.access.holds_live(Permission::AiChat).await
                {
                    return None;
                }
            }
            if let Some(part) = cursor.pending.pop_front() {
                match Event::default()
                    .id(part.seq.to_string())
                    .event("part")
                    .json_data(MessagePart::from(&part))
                {
                    Ok(event) => return Some((Ok(event), cursor)),
                    Err(error) => {
                        tracing::error!(%error, "failed to encode a chat part");
                        continue;
                    }
                }
            }
            match db::ai_chat::parts_after(
                &cursor.db,
                cursor.thread_id,
                cursor.last_seq,
                REPLAY_BATCH,
            )
            .await
            {
                Ok(rows) if !rows.is_empty() => {
                    if let Some(last) = rows.last() {
                        cursor.last_seq = last.seq;
                    }
                    cursor.pending.extend(rows);
                    continue;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::error!(%error, thread = cursor.thread_id, "failed to load chat parts");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            }
            let signal = loop {
                tokio::select! {
                    () = cursor.shutdown.cancelled() => return None,
                    () = tokio::time::sleep_until(cursor.next_check) => {
                        cursor.next_check = Instant::now() + CHECK_INTERVAL;
                        if cursor.access.revoked_now().await
                            || !cursor.access.holds_live(Permission::AiChat).await
                        {
                            return None;
                        }
                        continue;
                    }
                    event = cursor.events.recv() => {
                        match event {
                            Ok(event) => {
                                if cursor.access.revoked().await {
                                    return None;
                                }
                                if let Some(target_key) = event.target_api_key
                                    && Some(target_key) == cursor.access.api_key()
                                {
                                    return None;
                                }
                                if event.kind == "permissions.changed"
                                    && event.target_user.as_deref()
                                        == Some(cursor.access.user_id())
                                    && (cursor.access.revoked_now().await
                                        || !cursor.access.holds_live(Permission::AiChat).await)
                                {
                                    return None;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                if cursor.access.revoked_now().await
                                    || !cursor.access.holds_live(Permission::AiChat).await
                                {
                                    return None;
                                }
                            }
                            Err(broadcast::error::RecvError::Closed) => return None,
                        }
                        continue;
                    }
                    received = cursor.receiver.recv() => match received {
                        Ok(signal) if signal.thread_id == cursor.thread_id => break Some(signal),
                        Ok(_) => continue,
                        Err(broadcast::error::RecvError::Lagged(_)) => break None,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    },
                }
            };
            if let Some(signal) = signal
                && signal.closed
            {
                return None;
            }
        }
    })
}

fn spawn_turn(
    state: AppState,
    thread_id: i32,
    provider: Box<dyn Provider>,
    guard: TurnGuard,
    caller: Caller,
    provider_key: Option<String>,
    ip: ClientIp,
) {
    let turns = state.ai_turns.clone();
    turns.spawn(async move {
        let _guard = guard;
        run_turn(&state, thread_id, provider, caller, provider_key, ip).await;
    });
}

struct ChatToolExecutor {
    state: AppState,
    inner: crate::tools::ApiToolExecutor,
    thread_id: i32,
    ip: ClientIp,
    actor_name: String,
}

#[async_trait::async_trait]
impl ::tools::ToolExecutor for ChatToolExecutor {
    type Caller = Caller;

    async fn execute(
        &self,
        name: &str,
        args: serde_json::Value,
        caller: &Caller,
    ) -> Result<serde_json::Value, ::tools::ToolError> {
        let tool = ::tools::catalog()
            .get(name)
            .ok_or_else(|| ::tools::ToolError::UnknownTool(name.to_owned()))?;
        if tool.risk != ::tools::Risk::Read {
            return Err(::tools::ToolError::Forbidden);
        }
        let fresh = refreshed_caller(&self.state, caller)
            .await
            .ok_or(::tools::ToolError::Forbidden)?;
        let agent = fresh.with_agent("assistant");
        self.inner.execute(name, args, &agent).await
    }
}

#[async_trait::async_trait]
impl TurnSession for ChatToolExecutor {
    type Caller = Caller;

    async fn refresh(&self, caller: &Caller) -> Option<(Caller, Vec<::tools::ToolDef>)> {
        let fresh = refreshed_caller(&self.state, caller).await?;
        let tools = crate::tools::catalog_for(&fresh);
        Some((fresh, tools))
    }

    async fn request_approval(
        &self,
        caller: &Caller,
        call: &::ai::ToolCall,
    ) -> Result<serde_json::Value, ::tools::ToolError> {
        let fresh = refreshed_caller(&self.state, caller)
            .await
            .ok_or(::tools::ToolError::Forbidden)?;
        crate::ai_approvals::request_approval(&self.state, self.thread_id, &fresh, call).await
    }

    async fn audit(&self, caller: &Caller, call: &::ai::ToolCall, outcome: ToolOutcome) {
        let action = match outcome {
            ToolOutcome::Ok | ToolOutcome::Failed | ToolOutcome::Pending => "ai.tool_called",
            ToolOutcome::Denied | ToolOutcome::Unknown => "ai.tool_denied",
        };
        let event = AuditEvent::new(action)
            .target("ai_thread", self.thread_id)
            .data(serde_json::json!({
                "tool": call.name,
                "outcome": outcome.as_str(),
            }));
        let actor = Actor::named(&self.state, caller, &self.actor_name).await;
        record(&self.state, &actor, &self.ip, event).await;
    }

    async fn reserve_budget(
        &self,
        _caller: &Caller,
        estimated_tokens: u64,
    ) -> Result<ReserveOutcome, ::tools::ToolError> {
        let global_cap = crate::ai_settings::daily_token_cap(&self.state)
            .await
            .map_err(|_| {
                ::tools::ToolError::Failed("could not read the token budget".to_owned())
            })?;
        self.state
            .ai_budget
            .reserve(&self.state.db, None, 0, global_cap, estimated_tokens)
            .await
            .map_err(|_| ::tools::ToolError::Failed("could not read token usage".to_owned()))
    }

    async fn record_usage(
        &self,
        _caller: &Caller,
        reservation: BudgetReservation,
        usage: TokenUsage,
    ) -> Result<(), ::tools::ToolError> {
        let day = reservation.day.clone();
        let result: Result<(), ::tools::ToolError> = if usage.total() == 0 {
            Ok(())
        } else {
            db::ai_usage::record_attributed(
                &self.state.db,
                None,
                Some(self.thread_id),
                &day,
                usage.total(),
            )
            .await
            .map_err(|_| ::tools::ToolError::Failed("could not record token usage".to_owned()))
        };
        drop(reservation);
        result
    }
}

/// Why a caller could not be refreshed from live grants and credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RefreshFailure {
    /// The database check failed.
    Internal,
    /// The account, session or API key is disabled, expired or revoked.
    Unauthorized,
    /// The caller no longer holds `ai:chat` with the presented credential.
    Forbidden(Permission),
    /// An unenrolled user is covered by the two-factor requirement.
    TwoFactorRequired,
}

/// A refreshed caller plus the user's full live grants before API key
/// narrowing.
pub(crate) struct RefreshedCaller {
    pub(crate) caller: Caller,
    pub(crate) user_permissions: EffectivePermissions,
}

/// Reloads live grants, session and API key subset before a tool executes.
pub(crate) async fn refresh_caller(
    state: &AppState,
    caller: &Caller,
) -> Result<RefreshedCaller, RefreshFailure> {
    let grants = db::access::grants_of_user(&state.db, caller.user_id())
        .await
        .map_err(|error| {
            tracing::error!(%error, user = %caller.user_id(), "failed to load live permissions");
            RefreshFailure::Internal
        })?;
    if grants.disabled || state.policy.is_disabled(caller.user_id()) {
        return Err(RefreshFailure::Unauthorized);
    }
    if let Some(id) = caller.session_id() {
        use better_auth::seaorm::sea_orm::EntityTrait;

        match db::auth_schema::session::Entity::find_by_id(id)
            .one(&state.db)
            .await
        {
            Ok(Some(session))
                if session.user_id == caller.user_id()
                    && session.expires_at > chrono::Utc::now() => {}
            Ok(_) => return Err(RefreshFailure::Unauthorized),
            Err(error) => {
                tracing::error!(%error, session = id, "failed to load live session");
                return Err(RefreshFailure::Internal);
            }
        }
    }
    let user_permissions =
        EffectivePermissions::from_scoped(grants.is_owner, grants.scoped_permissions);
    let permissions = match caller.api_key() {
        Some(key_id) => {
            let key = match db::api_keys::find(&state.db, key_id).await {
                Ok(Some(key)) if key.user_id == caller.user_id() => key,
                Ok(_) => return Err(RefreshFailure::Unauthorized),
                Err(error) => {
                    tracing::error!(%error, key = key_id, "failed to load live API key");
                    return Err(RefreshFailure::Internal);
                }
            };
            let narrowed = key
                .permissions
                .iter()
                .filter_map(|name| name.parse::<Permission>().ok())
                .filter_map(|permission| {
                    user_permissions
                        .scope(permission)
                        .map(|scope| (permission.as_str(), scope.clone()))
                });
            EffectivePermissions::from_scoped(false, narrowed)
        }
        None => user_permissions.clone(),
    };
    let fresh = Caller::new(
        caller.user_id(),
        permissions,
        caller.api_key(),
        caller.session_id().map(str::to_owned),
    );
    if !fresh.has(Permission::AiChat) {
        return Err(RefreshFailure::Forbidden(Permission::AiChat));
    }
    match crate::auth_settings::required(state, &fresh).await {
        Ok(false) => {}
        Ok(true) => return Err(RefreshFailure::TwoFactorRequired),
        Err(error) => {
            tracing::error!(code = %error.code, "failed to check the two-factor requirement");
            return Err(RefreshFailure::Internal);
        }
    }
    Ok(RefreshedCaller {
        caller: fresh,
        user_permissions,
    })
}

async fn audit_budget_exceeded(
    state: &AppState,
    thread_id: i32,
    caller: &Caller,
    actor_name: &str,
    ip: &ClientIp,
    limit: BudgetLimit,
) {
    let limit_name = match limit {
        BudgetLimit::Rule => "rule",
        BudgetLimit::Global => "global",
    };
    let event = AuditEvent::new("ai.budget_exceeded")
        .target("ai_thread", thread_id)
        .data(serde_json::json!({ "limit": limit_name }));
    let actor = Actor::named(state, caller, actor_name).await;
    record(state, &actor, ip, event).await;
}

/// Reloads live access and discards why a refresh failed.
pub(crate) async fn refreshed_caller(state: &AppState, caller: &Caller) -> Option<Caller> {
    refresh_caller(state, caller)
        .await
        .ok()
        .map(|fresh| fresh.caller)
}

async fn run_turn(
    state: &AppState,
    thread_id: i32,
    provider: Box<dyn Provider>,
    caller: Caller,
    provider_key: Option<String>,
    ip: ClientIp,
) {
    // Subscribe before the history read so a thread closed during it is not missed.
    let mut closed = state.ai_chat.subscribe();
    let parts = match db::ai_chat::parts(&state.db, thread_id).await {
        Ok(parts) => parts,
        Err(error) => {
            tracing::error!(%error, thread = thread_id, "failed to load chat history");
            if let Ok(Some(_)) = db::ai_chat::append_part(
                &state.db,
                thread_id,
                db::ai_chat::ROLE_ASSISTANT,
                db::ai_chat::KIND_ERROR,
                "The chat history could not be loaded.",
            )
            .await
            {
                state.ai_chat.notify(thread_id);
            }
            return;
        }
    };
    if parts.is_empty() {
        return;
    }
    let limits = match crate::ai_settings::turn_limits(state).await {
        Ok(limits) => limits,
        Err(problem) => {
            tracing::error!(code = %problem.code, "failed to load AI turn limits");
            if let Ok(Some(_)) = db::ai_chat::append_part(
                &state.db,
                thread_id,
                db::ai_chat::ROLE_ASSISTANT,
                db::ai_chat::KIND_ERROR,
                "The assistant limits could not be loaded.",
            )
            .await
            {
                state.ai_chat.notify(thread_id);
            }
            return;
        }
    };
    let actor_name = match db::users::find(&state.db, caller.user_id()).await {
        Ok(Some(detail)) => detail.user.name,
        _ => caller.user_id().to_owned(),
    };
    let mut messages: Vec<Message> = conversation(&parts)
        .into_iter()
        .map(Message::from)
        .collect();
    let executor = ChatToolExecutor {
        state: state.clone(),
        inner: crate::tools::ApiToolExecutor::new(state.clone()),
        thread_id,
        ip: ip.clone(),
        actor_name: actor_name.clone(),
    };
    let secrets: Vec<String> = provider_key.into_iter().collect();
    let (sender, mut receiver) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let turn_caller = caller.clone();
    let call = tokio::spawn(async move {
        let secret_refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
        run_tool_loop(
            &*provider,
            &executor,
            &executor,
            &turn_caller,
            &mut messages,
            sender,
            TurnOptions {
                secrets: &secret_refs,
                cancel: &task_cancel,
                limits,
            },
        )
        .await
    });
    enum Stop {
        Shutdown,
        Deleted,
    }
    let mut stop = None;
    loop {
        tokio::select! {
            biased;
            () = state.shutdown.cancelled() => {
                cancel.cancel();
                stop = Some(Stop::Shutdown);
                break;
            }
            signal = closed.recv() => {
                match signal {
                    Ok(signal) if signal.thread_id == thread_id && signal.closed => {
                        cancel.cancel();
                        stop = Some(Stop::Deleted);
                        break;
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {
                        cancel.cancel();
                        stop = Some(Stop::Deleted);
                        break;
                    }
                }
            }
            delta = receiver.recv() => {
                let Some(delta) = delta else { break };
                if delta.is_empty() {
                    continue;
                }
                match db::ai_chat::append_part(
                    &state.db,
                    thread_id,
                    db::ai_chat::ROLE_ASSISTANT,
                    db::ai_chat::KIND_DELTA,
                    &delta,
                ).await {
                    Ok(Some(_)) => state.ai_chat.notify(thread_id),
                    Ok(None) => {
                        cancel.cancel();
                        stop = Some(Stop::Deleted);
                        break;
                    }
                    Err(error) => {
                        tracing::error!(%error, thread = thread_id, "failed to store a chat delta");
                    }
                }
            }
        }
    }
    if stop.is_some() {
        cancel.cancel();
    }
    let outcome = call.await;
    match stop {
        Some(Stop::Deleted) => return,
        Some(Stop::Shutdown) => {
            if let Ok(Some(_)) = db::ai_chat::append_part(
                &state.db,
                thread_id,
                db::ai_chat::ROLE_ASSISTANT,
                db::ai_chat::KIND_ERROR,
                "The reply was interrupted by shutdown.",
            )
            .await
            {
                state.ai_chat.notify(thread_id);
            }
            return;
        }
        None => {}
    }
    let outcome: Result<(), String> = match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(LoopError::BudgetExceeded(limit))) => {
            audit_budget_exceeded(state, thread_id, &caller, &actor_name, &ip, limit).await;
            Err(LoopError::BudgetExceeded(limit).to_string())
        }
        Ok(Err(error)) => Err(error.to_string()),
        Err(error) => {
            tracing::error!(%error, thread = thread_id, "AI provider task failed");
            Err("The provider call failed.".to_owned())
        }
    };
    let (kind, content) = match outcome {
        Ok(()) => (db::ai_chat::KIND_DONE, String::new()),
        Err(error) => (db::ai_chat::KIND_ERROR, error),
    };
    match db::ai_chat::append_part(
        &state.db,
        thread_id,
        db::ai_chat::ROLE_ASSISTANT,
        kind,
        &content,
    )
    .await
    {
        Ok(Some(_)) => state.ai_chat.notify(thread_id),
        Ok(None) => {}
        Err(error) => {
            tracing::error!(%error, thread = thread_id, "failed to store the chat turn end");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(seq: i64, role: &str, kind: &str, content: &str) -> ai_messages::Model {
        ai_messages::Model {
            id: seq as i32,
            thread_id: 1,
            seq,
            role: role.to_owned(),
            kind: kind.to_owned(),
            content: content.to_owned(),
            created_at: "2026-12-20T00:00:00.000Z".to_owned(),
        }
    }

    #[test]
    fn assembles_deltas_into_one_assistant_message() {
        let parts = vec![
            part(1, "user", "message", "hello"),
            part(2, "assistant", "delta", "Hel"),
            part(3, "assistant", "delta", "lo"),
            part(4, "assistant", "done", ""),
        ];
        let messages = assemble_messages(&parts, false);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "hello");
        assert_eq!(messages[1].content, "Hello");
        assert_eq!(messages[1].state, "complete");

        let wire = conversation(&parts);
        assert_eq!(wire.len(), 2);
        assert_eq!(wire[1].role, Role::Assistant);
        assert_eq!(wire[1].content, "Hello");
    }

    #[test]
    fn marks_error_parts_and_keeps_partial_text() {
        let parts = vec![
            part(1, "user", "message", "hello"),
            part(2, "assistant", "delta", "Hel"),
            part(
                3,
                "assistant",
                "error",
                "the provider is rate limiting requests",
            ),
        ];
        let messages = assemble_messages(&parts, false);
        assert_eq!(messages[1].content, "Hel");
        assert_eq!(messages[1].state, "error");
        assert_eq!(
            messages[1].error.as_deref(),
            Some("the provider is rate limiting requests")
        );
    }

    #[test]
    fn an_unclosed_delta_is_an_error_only_when_no_turn_is_active() {
        let parts = vec![
            part(1, "user", "message", "hello"),
            part(2, "assistant", "delta", "Hel"),
        ];
        let active = assemble_messages(&parts, true);
        assert_eq!(active[1].state, "streaming");
        let orphaned = assemble_messages(&parts, false);
        assert_eq!(orphaned[1].state, "error");
        assert_eq!(
            orphaned[1].error.as_deref(),
            Some(db::ai_chat::INTERRUPTED_REPLY)
        );
    }

    #[tokio::test]
    async fn activity_is_sampled_before_the_parts_are_loaded() {
        let turns = TurnSet::default();
        let guard = turns.try_start(1).expect("turn starts");
        let stale = vec![
            part(1, "user", "message", "hello"),
            part(2, "assistant", "delta", "Done."),
        ];
        let (parts, in_progress) = load_thread_parts(&turns, 1, async move {
            drop(guard);
            Ok::<_, ()>(stale)
        })
        .await
        .unwrap();
        assert!(in_progress);
        let messages = assemble_messages(&parts, in_progress);
        assert_eq!(messages[1].state, "streaming");
    }

    #[test]
    fn a_new_user_message_closes_an_open_assistant_run() {
        let parts = vec![
            part(1, "user", "message", "first"),
            part(2, "assistant", "delta", "partial"),
            part(3, "user", "message", "second"),
        ];
        let messages = assemble_messages(&parts, true);
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].state, "error");
        assert_eq!(
            messages[1].error.as_deref(),
            Some(db::ai_chat::INTERRUPTED_REPLY)
        );
        assert_eq!(messages[2].state, "complete");
    }

    #[test]
    fn title_and_content_are_checked() {
        assert_eq!(checked_title(None).unwrap(), "New chat");
        assert_eq!(checked_title(Some("  ")).unwrap(), "New chat");
        assert_eq!(checked_title(Some("A chat")).unwrap(), "A chat");
        assert!(checked_title(Some(&"x".repeat(121))).is_err());
        assert!(checked_nonempty_title("  ").is_err());
        assert_eq!(checked_nonempty_title(" Renamed ").unwrap(), "Renamed");
        assert!(checked_nonempty_title(&"x".repeat(121)).is_err());
        assert!(checked_content("  ").is_err());
        assert_eq!(checked_content(" hello ").unwrap(), "hello");
        assert_eq!(auto_title("First line\nsecond"), "First line");
        let long = "a".repeat(70);
        assert_eq!(auto_title(&long).chars().count(), 61);
    }

    #[tokio::test]
    async fn a_two_factor_requirement_refuses_the_tool_as_forbidden() {
        use ::tools::ToolExecutor;
        use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
        use db::entities::{role_permissions, roles, user_roles};

        let (db, _dir) = db::testing::temp_db().await;
        db::testing::insert_user(&db, "u1").await;
        let role = roles::ActiveModel {
            name: Set("Reader".into()),
            is_owner: Set(false),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        for permission in ["ai:chat", "library:read"] {
            role_permissions::ActiveModel {
                role_id: Set(role.id),
                permission: Set(permission.into()),
            }
            .insert(&db)
            .await
            .unwrap();
        }
        user_roles::ActiveModel {
            user_id: Set("u1".into()),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&db)
        .await
        .unwrap();
        let state = AppState::new(db, "test secret", None).await.unwrap();
        db::settings::set_string(
            &state.db,
            crate::auth_settings::REQUIRE_TWO_FACTOR_KEY,
            "all",
        )
        .await
        .unwrap();
        let executor = ChatToolExecutor {
            state: state.clone(),
            inner: crate::tools::ApiToolExecutor::new(state),
            thread_id: 1,
            ip: ClientIp::default(),
            actor_name: "u1".into(),
        };
        let caller = Caller::new(
            "u1",
            EffectivePermissions::new(false, ["ai:chat", "library:read"]),
            None,
            None,
        );
        let error = executor
            .execute("list_movies", serde_json::json!({}), &caller)
            .await
            .unwrap_err();
        assert_eq!(error, ::tools::ToolError::Forbidden);
        assert_eq!(error.to_string(), "permission denied");
    }

    #[tokio::test]
    async fn a_thread_close_during_the_history_read_cancels_the_turn() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use ai::{DeltaSender, ProviderError, ProviderTest, ToolReply};
        use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set, TransactionTrait};
        use db::entities::{role_permissions, roles, user_roles};

        struct CountingProvider {
            calls: Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl Provider for CountingProvider {
            async fn chat(&self, _messages: &[ChatMessage]) -> Result<String, ProviderError> {
                unreachable!()
            }

            async fn chat_stream_with_tools(
                &self,
                _messages: &[Message],
                _tools: &[::tools::ToolDef],
                _deltas: DeltaSender,
            ) -> Result<ToolReply, ai::ProviderReplyError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(ToolReply {
                    content: "late".into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                })
            }

            async fn test(&self) -> Result<ProviderTest, ProviderError> {
                unreachable!()
            }
        }

        let (db, _dir) = db::testing::temp_db().await;
        db::testing::insert_user(&db, "u1").await;
        let role = roles::ActiveModel {
            name: Set("Reader".into()),
            is_owner: Set(false),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        role_permissions::ActiveModel {
            role_id: Set(role.id),
            permission: Set("ai:chat".into()),
        }
        .insert(&db)
        .await
        .unwrap();
        user_roles::ActiveModel {
            user_id: Set("u1".into()),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&db)
        .await
        .unwrap();
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let thread = db::ai_chat::create_thread(&state.db, "u1", "New chat", None)
            .await
            .unwrap();
        db::ai_chat::append_part(
            &state.db,
            thread.id,
            db::ai_chat::ROLE_USER,
            db::ai_chat::KIND_MESSAGE,
            "hello",
        )
        .await
        .unwrap();

        let mut held = Vec::new();
        while let Ok(Ok(txn)) =
            tokio::time::timeout(Duration::from_millis(50), state.db.begin()).await
        {
            held.push(txn);
        }
        assert!(!held.is_empty(), "the pool held a connection");

        let calls = Arc::new(AtomicUsize::new(0));
        let provider_calls = Arc::clone(&calls);
        let turn_state = state.clone();
        let thread_id = thread.id;
        let caller = Caller::new(
            "u1",
            EffectivePermissions::new(false, ["ai:chat"]),
            None,
            None,
        );
        let turn = tokio::spawn(async move {
            run_turn(
                &turn_state,
                thread_id,
                Box::new(CountingProvider {
                    calls: provider_calls,
                }),
                caller,
                None,
                ClientIp::default(),
            )
            .await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        state.ai_chat.close(thread_id);
        for txn in held {
            txn.rollback().await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), turn)
            .await
            .expect("the closed turn ended")
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let parts = db::ai_chat::parts(&state.db, thread_id).await.unwrap();
        assert_eq!(parts.len(), 1);
    }
    #[tokio::test]
    async fn invalid_turn_limits_fail_the_turn_without_a_provider_call() {
        use ai::{DeltaSender, ProviderReplyError, ToolReply};
        use better_auth::seaorm::sea_orm::ConnectionTrait;

        struct PanickingProvider;

        #[async_trait::async_trait]
        impl Provider for PanickingProvider {
            async fn chat(&self, _messages: &[ChatMessage]) -> Result<String, ai::ProviderError> {
                panic!("the provider must not be called")
            }

            async fn chat_stream_with_tools(
                &self,
                _messages: &[Message],
                _tools: &[::tools::ToolDef],
                _deltas: DeltaSender,
            ) -> Result<ToolReply, ProviderReplyError> {
                panic!("the provider must not be called")
            }

            async fn test(&self) -> Result<ai::ProviderTest, ai::ProviderError> {
                unreachable!()
            }
        }

        let (db, _dir) = db::testing::temp_db().await;
        db::testing::insert_user(&db, "u1").await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let thread = db::ai_chat::create_thread(&state.db, "u1", "New chat", None)
            .await
            .unwrap();
        db::ai_chat::append_part(
            &state.db,
            thread.id,
            db::ai_chat::ROLE_USER,
            db::ai_chat::KIND_MESSAGE,
            "hello",
        )
        .await
        .unwrap();
        state
            .db
            .execute_unprepared("DROP TABLE settings")
            .await
            .unwrap();
        let caller = Caller::new(
            "u1",
            EffectivePermissions::new(true, Vec::<&str>::new()),
            None,
            None,
        );
        run_turn(
            &state,
            thread.id,
            Box::new(PanickingProvider),
            caller,
            None,
            ClientIp::default(),
        )
        .await;
        let parts = db::ai_chat::parts(&state.db, thread.id).await.unwrap();
        let last = parts.last().expect("an error part");
        assert_eq!(last.kind, db::ai_chat::KIND_ERROR);
        assert_eq!(last.content, "The assistant limits could not be loaded.");
    }

    #[tokio::test]
    async fn usage_is_recorded_on_the_reserved_day() {
        let (db, _dir) = db::testing::temp_db().await;
        db::testing::insert_user(&db, "u1").await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let thread = db::ai_chat::create_thread(&state.db, "u1", "New chat", None)
            .await
            .unwrap();
        let executor = ChatToolExecutor {
            state: state.clone(),
            inner: crate::tools::ApiToolExecutor::new(state.clone()),
            thread_id: thread.id,
            ip: ClientIp::default(),
            actor_name: "u1".into(),
        };
        let caller = Caller::new(
            "u1",
            EffectivePermissions::new(true, Vec::<&str>::new()),
            None,
            None,
        );
        let reservation = ai::BudgetReservation::new("2000-01-01", 50, ai::DailyBudget::default());
        <ChatToolExecutor as TurnSession>::record_usage(
            &executor,
            &caller,
            reservation,
            TokenUsage {
                input: 30,
                output: 20,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            db::ai_usage::total_for_day(&state.db, "2000-01-01")
                .await
                .unwrap(),
            50
        );
        let today = db::now();
        let today = db::ai_usage::day_of(&today);
        assert_eq!(
            db::ai_usage::total_for_day(&state.db, today).await.unwrap(),
            0
        );
    }
}
