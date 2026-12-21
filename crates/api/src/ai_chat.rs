//! AI chat threads and streaming (ADR 0015, docs/04-database.md,
//! docs/05-api.md, #522). Threads belong to one user. A queued turn runs in a
//! background task, stores every part, and wakes the stream followers; a
//! dropped stream reconnects with `?after=<seq>` and replays what it missed.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai::{ChatMessage, Provider, Role};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use db::entities::{ai_messages, ai_threads};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{AiChat, Require};
use crate::error::Problem;
use crate::shutdown::ShutdownToken;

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

/// Assembles stored parts into the logical messages a history view shows.
pub(crate) fn assemble_messages(parts: &[ai_messages::Model]) -> Vec<ThreadMessage> {
    let mut messages: Vec<ThreadMessage> = Vec::new();
    let mut assistant: Option<usize> = None;
    for part in parts {
        match (part.role.as_str(), part.kind.as_str()) {
            (db::ai_chat::ROLE_USER, db::ai_chat::KIND_MESSAGE) => {
                assistant = None;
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
    let parts = db::ai_chat::parts(&state.db, thread.id)
        .await
        .map_err(failed)?;
    let last_seq = parts.iter().map(|part| part.seq).max().unwrap_or(0);
    let messages = assemble_messages(&parts);
    Ok(Json(ThreadDetail {
        id: thread.id,
        title: thread.title,
        provider_id: thread.provider_id,
        created_at: thread.created_at,
        updated_at: thread.updated_at,
        last_seq,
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
    let title = checked_title(Some(&body.title))?;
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
    Path(id): Path<i32>,
    Json(body): Json<NewMessage>,
) -> Result<(StatusCode, Json<MessagePart>), Problem> {
    let thread = load_owned(&state, id, caller.user_id()).await?;
    let content = checked_content(&body.content)?;
    let provider_model = provider_for_thread(&state, &thread).await?;
    let provider = crate::ai_providers::build_provider(&state, &provider_model)?;
    let Some(guard) = state.ai_turns.try_start(thread.id) else {
        return Err(Problem::conflict(
            "turn_in_progress",
            "A reply is already being generated for this thread",
        ));
    };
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
    spawn_turn(state.clone(), thread.id, provider, guard);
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
    let stream = thread_stream(
        state.db.clone(),
        state.shutdown.clone(),
        id,
        after,
        receiver,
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
    pending: VecDeque<ai_messages::Model>,
}

fn thread_stream(
    db: db::DatabaseConnection,
    shutdown: ShutdownToken,
    thread_id: i32,
    after: i64,
    receiver: broadcast::Receiver<ChatSignal>,
) -> impl Stream<Item = Result<Event, Infallible>> + use<> {
    let cursor = StreamCursor {
        db,
        shutdown,
        thread_id,
        last_seq: after,
        receiver,
        pending: VecDeque::new(),
    };
    stream::unfold(cursor, |mut cursor| async move {
        loop {
            if cursor.shutdown.is_cancelled() {
                return None;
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
            let signal = tokio::select! {
                () = cursor.shutdown.cancelled() => return None,
                signal = cursor.receiver.recv() => signal,
            };
            match signal {
                Ok(signal) if signal.thread_id == cursor.thread_id => {
                    if signal.closed {
                        return None;
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
}

fn spawn_turn(state: AppState, thread_id: i32, provider: Box<dyn Provider>, guard: TurnGuard) {
    tokio::spawn(async move {
        let _guard = guard;
        run_turn(&state, thread_id, provider).await;
    });
}

async fn run_turn(state: &AppState, thread_id: i32, provider: Box<dyn Provider>) {
    let parts = match db::ai_chat::parts(&state.db, thread_id).await {
        Ok(parts) => parts,
        Err(error) => {
            tracing::error!(%error, thread = thread_id, "failed to load chat history");
            return;
        }
    };
    let messages = conversation(&parts);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let call = tokio::spawn(async move { provider.chat_stream(&messages, sender).await });
    let mut interrupted = false;
    loop {
        tokio::select! {
            () = state.shutdown.cancelled() => {
                call.abort();
                interrupted = true;
                break;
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
                        call.abort();
                        return;
                    }
                    Err(error) => {
                        tracing::error!(%error, thread = thread_id, "failed to store a chat delta");
                    }
                }
            }
        }
    }
    if interrupted {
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
    let outcome: Result<(), String> = match call.await {
        Ok(Ok(())) => Ok(()),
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
        let messages = assemble_messages(&parts);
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
        let messages = assemble_messages(&parts);
        assert_eq!(messages[1].content, "Hel");
        assert_eq!(messages[1].state, "error");
        assert_eq!(
            messages[1].error.as_deref(),
            Some("the provider is rate limiting requests")
        );
    }

    #[test]
    fn title_and_content_are_checked() {
        assert_eq!(checked_title(None).unwrap(), "New chat");
        assert_eq!(checked_title(Some("  ")).unwrap(), "New chat");
        assert_eq!(checked_title(Some("A chat")).unwrap(), "A chat");
        assert!(checked_title(Some(&"x".repeat(121))).is_err());
        assert!(checked_content("  ").is_err());
        assert_eq!(checked_content(" hello ").unwrap(), "hello");
        assert_eq!(auto_title("First line\nsecond"), "First line");
        let long = "a".repeat(70);
        assert_eq!(auto_title(&long).chars().count(), 61);
    }
}
