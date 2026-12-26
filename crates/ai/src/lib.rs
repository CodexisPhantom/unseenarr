//! AI providers (ADR 0015): the provider trait and the OpenAI-compatible and
//! Ollama clients. Requests go through the shared outbound URL check.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, AUTHORIZATION};
use serde_json::Value;
use tokio::sync::mpsc::Sender;
use tools::ToolDef;
use unseenarr_core::http::{MAX_RESPONSE_BYTES, OutboundClient, UrlError};

mod ollama;
mod openai;
pub mod rules;
mod tool_loop;

pub use ollama::OllamaClient;
pub use openai::OpenAiCompatibleClient;
pub use tool_loop::{
    BudgetLimit, BudgetReservation, DailyBudget, LoopError, MAX_TOKENS_PER_TURN,
    MAX_TOOL_CALLS_PER_TURN, MAX_TOOL_ITERATIONS, MAX_TOOL_RESULT_CHARS, Message, PROVIDER_TIMEOUT,
    ReserveOutcome, TokenUsage, ToolCall, ToolOutcome, ToolReply, TurnLimits, TurnOptions,
    TurnSession, estimate_tokens, quote_result, run_tool_loop,
};

/// The OpenAI-compatible provider kind, stored in `ai_providers.kind`.
pub const OPENAI_COMPATIBLE: &str = "openai_compatible";
/// The Ollama provider kind, stored in `ai_providers.kind`.
pub const OLLAMA: &str = "ollama";

/// The role of one chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    /// The role name the provider APIs expect.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// One message in a chat request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

impl ChatMessage {
    #[must_use]
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
        }
    }

    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
        }
    }
}

/// What a successful provider test found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTest {
    /// The configured model, which the provider lists.
    pub model: String,
    /// How many models the provider listed.
    pub models: usize,
}

/// Why a provider call failed. Messages never include the API key or a raw
/// response body.
#[derive(Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// The URL failed the outbound check.
    Url(UrlError),
    /// The provider answered 401 or 403.
    Unauthorized,
    /// The provider listed models and did not include the configured one.
    ModelMissing(String),
    /// The provider answered 429.
    RateLimited,
    /// The provider did not answer within the configured timeout.
    Timeout,
    /// No answer, an HTTP failure, or an answer that is not the provider's.
    Unavailable(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(f, "{error}"),
            Self::Unauthorized => f.write_str("the provider refused the API key"),
            Self::ModelMissing(model) => write!(f, "the provider does not list `{model}`"),
            Self::RateLimited => f.write_str("the provider is rate limiting requests"),
            Self::Timeout => f.write_str("the provider did not answer in time"),
            Self::Unavailable(reason) => write!(f, "the provider is not available: {reason}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// A failed provider call plus any token usage the provider saw before the
/// failure.
#[derive(Debug, PartialEq, Eq)]
pub struct ProviderReplyError {
    pub error: ProviderError,
    pub usage: TokenUsage,
}

impl ProviderReplyError {
    #[must_use]
    pub const fn new(error: ProviderError, usage: TokenUsage) -> Self {
        Self { error, usage }
    }
}

impl From<ProviderError> for ProviderReplyError {
    fn from(error: ProviderError) -> Self {
        Self {
            error,
            usage: TokenUsage::default(),
        }
    }
}

impl fmt::Display for ProviderReplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for ProviderReplyError {}

impl From<UrlError> for ProviderError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

/// Where a provider sends the assistant's reply deltas while streaming.
pub type DeltaSender = Sender<String>;

/// A chat provider behind one trait.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Sends the conversation and returns the assistant's reply.
    async fn chat(&self, messages: &[ChatMessage]) -> Result<String, ProviderError>;
    /// Sends the conversation and streams the assistant's reply as text deltas.
    ///
    /// The default implementation wraps a non-streaming reply in one delta so
    /// providers that do not stream keep working behind the trait.
    async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        deltas: DeltaSender,
    ) -> Result<(), ProviderError> {
        let reply = self.chat(messages).await?;
        if !reply.is_empty() {
            let _ = deltas.send(reply).await;
        }
        Ok(())
    }
    /// Sends a tool-aware conversation and streams text deltas, returning
    /// the assistant text and any tool calls it requested.
    async fn chat_stream_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        deltas: DeltaSender,
    ) -> Result<ToolReply, ProviderReplyError> {
        let _ = (messages, tools, deltas);
        Err(
            ProviderError::Unavailable("the provider does not support tool calls".to_owned())
                .into(),
        )
    }
    /// Checks the endpoint, key and configured model.
    async fn test(&self) -> Result<ProviderTest, ProviderError>;
}

/// Builds a provider client for `kind`, or `None` for an unknown kind.
#[must_use]
pub fn client(
    kind: &str,
    http: OutboundClient,
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
) -> Option<Box<dyn Provider>> {
    match kind {
        OPENAI_COMPATIBLE => Some(Box::new(OpenAiCompatibleClient::new(
            http, base_url, api_key, model,
        ))),
        OLLAMA => Some(Box::new(OllamaClient::new(http, base_url, api_key, model))),
        _ => None,
    }
}

pub(crate) fn wire_messages(messages: &[ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| {
            serde_json::json!({
                "role": message.role.as_str(),
                "content": message.content,
            })
        })
        .collect()
}

pub(crate) fn wire_tools(tools: &[ToolDef]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            serde_json::json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                }
            })
        })
        .collect()
}

/// Time a streaming provider may wait for its next body chunk.
pub(crate) const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) fn request(
    http: &OutboundClient,
    base_url: &str,
    api_key: Option<&str>,
    method: reqwest::Method,
    path: &str,
) -> Result<reqwest::RequestBuilder, ProviderError> {
    request_builder(http, base_url, api_key, method, path, false)
}

pub(crate) fn stream_request(
    http: &OutboundClient,
    base_url: &str,
    api_key: Option<&str>,
    method: reqwest::Method,
    path: &str,
) -> Result<reqwest::RequestBuilder, ProviderError> {
    request_builder(http, base_url, api_key, method, path, true)
}

fn request_builder(
    http: &OutboundClient,
    base_url: &str,
    api_key: Option<&str>,
    method: reqwest::Method,
    path: &str,
    streaming: bool,
) -> Result<reqwest::RequestBuilder, ProviderError> {
    let url = format!("{base_url}{path}");
    let request = if streaming {
        http.streaming_request(method, &url)?
    } else {
        http.request(method, &url)?
    };
    let request = request.header(ACCEPT, "application/json");
    let request = match api_key {
        Some(key) => request.header(AUTHORIZATION, format!("Bearer {key}")),
        None => request,
    };
    Ok(request)
}

pub(crate) async fn answer(
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, ProviderError> {
    let response = request.send().await.map_err(request_failed)?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(status_failed(response.status()))
    }
}

pub(crate) async fn read_answer(mut response: reqwest::Response) -> Result<Vec<u8>, ProviderError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_failed)? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(ProviderError::Unavailable(
                "the answer was too large".to_owned(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(crate) fn request_failed(error: reqwest::Error) -> ProviderError {
    // `without_url`: the error must not echo an address or credentials.
    ProviderError::Unavailable(error.without_url().to_string())
}

pub(crate) fn status_failed(status: reqwest::StatusCode) -> ProviderError {
    match status {
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            ProviderError::Unauthorized
        }
        reqwest::StatusCode::TOO_MANY_REQUESTS => ProviderError::RateLimited,
        other => ProviderError::Unavailable(format!("answered HTTP {}", other.as_u16())),
    }
}

/// Reads the next body chunk, failing when the provider sends nothing for
/// [`STREAM_IDLE_TIMEOUT`].
pub(crate) async fn next_chunk(
    response: &mut reqwest::Response,
) -> Result<Option<Vec<u8>>, ProviderError> {
    next_chunk_within(response, STREAM_IDLE_TIMEOUT).await
}

async fn next_chunk_within(
    response: &mut reqwest::Response,
    idle: Duration,
) -> Result<Option<Vec<u8>>, ProviderError> {
    match tokio::time::timeout(idle, response.chunk()).await {
        Ok(Ok(Some(chunk))) => Ok(Some(chunk.to_vec())),
        Ok(Ok(None)) => Ok(None),
        Ok(Err(error)) => Err(request_failed(error)),
        Err(_) => Err(ProviderError::Unavailable(
            "the provider stopped sending the answer".to_owned(),
        )),
    }
}

/// Drains complete lines from `buffer`, keeping any unfinished tail.
pub(crate) fn take_lines(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut lines = Vec::new();
    let mut start = 0;
    while let Some(offset) = buffer[start..].iter().position(|byte| *byte == b'\n') {
        let mut end = start + offset;
        if end > start && buffer[end - 1] == b'\r' {
            end -= 1;
        }
        lines.push(String::from_utf8_lossy(&buffer[start..end]).into_owned());
        start += offset + 1;
    }
    if start > 0 {
        buffer.drain(..start);
    }
    lines
}

pub(crate) fn invalid_answer() -> ProviderError {
    ProviderError::Unavailable("the answer was not valid JSON".to_owned())
}

pub(crate) fn missing_reply() -> ProviderError {
    ProviderError::Unavailable("the answer held no assistant message".to_owned())
}

pub(crate) fn provider_error() -> ProviderError {
    ProviderError::Unavailable("the provider returned an error".to_owned())
}

pub(crate) fn stream_truncated() -> ProviderError {
    ProviderError::Unavailable("the provider closed the stream before it finished".to_owned())
}

#[cfg(test)]
pub(crate) async fn chunked_server(chunks: Vec<Vec<u8>>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..position]);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if request.len() >= position + 4 + length {
                    break;
                }
            }
        }
        let total: usize = chunks.iter().map(Vec::len).sum();
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
        );
        socket.write_all(header.as_bytes()).await.unwrap();
        for chunk in chunks {
            socket.write_all(&chunk).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    format!("http://{addr}/v1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_lines_returns_every_complete_line_and_keeps_the_tail() {
        let mut buffer = b"one\r\ntwo\nthree".to_vec();
        assert_eq!(take_lines(&mut buffer), vec!["one", "two"]);
        assert_eq!(buffer, b"three");
        buffer.extend_from_slice(b"\nfour\r\n");
        assert_eq!(take_lines(&mut buffer), vec!["three", "four"]);
        assert!(buffer.is_empty());
    }

    #[tokio::test]
    async fn a_stalled_stream_chunk_times_out() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let client = OutboundClient::new().unwrap();
        let mut response = client
            .streaming_request(reqwest::Method::POST, &format!("http://{addr}/"))
            .unwrap()
            .send()
            .await
            .unwrap();
        let error = next_chunk_within(&mut response, Duration::from_millis(80))
            .await
            .unwrap_err();
        assert!(matches!(error, ProviderError::Unavailable(_)), "{error}");
    }

    #[test]
    fn role_names_match_the_wire_values() {
        assert_eq!(Role::System.as_str(), "system");
        assert_eq!(Role::User.as_str(), "user");
        assert_eq!(Role::Assistant.as_str(), "assistant");
    }

    #[test]
    fn messages_serialize_with_their_roles() {
        let messages = [ChatMessage::system("be brief"), ChatMessage::user("hello")];
        assert_eq!(
            wire_messages(&messages),
            vec![
                serde_json::json!({ "role": "system", "content": "be brief" }),
                serde_json::json!({ "role": "user", "content": "hello" }),
            ]
        );
    }

    #[test]
    fn client_builds_known_kinds_and_rejects_unknown_ones() {
        let http = OutboundClient::new().unwrap();
        assert!(
            client(
                OPENAI_COMPATIBLE,
                http.clone(),
                "https://api.openai.example/v1",
                None,
                "gpt-test",
            )
            .is_some()
        );
        assert!(
            client(
                OLLAMA,
                http.clone(),
                "http://ollama:11434",
                None,
                "llama3.2"
            )
            .is_some()
        );
        assert!(
            client(
                "anthropic",
                http,
                "https://api.anthropic.example",
                None,
                "claude"
            )
            .is_none()
        );
    }

    #[test]
    fn errors_name_no_secret() {
        let error = ProviderError::Url(UrlError::Address);
        assert_eq!(error.to_string(), "this address is not allowed");
        let error = ProviderError::Unauthorized;
        assert_eq!(error.to_string(), "the provider refused the API key");
        let error = ProviderError::Unavailable("answered HTTP 500".to_owned());
        assert_eq!(
            error.to_string(),
            "the provider is not available: answered HTTP 500"
        );
    }
}
