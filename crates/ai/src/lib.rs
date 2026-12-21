//! AI providers (ADR 0015): the provider trait and the OpenAI-compatible and
//! Ollama clients. Requests go through the shared outbound URL check.

use std::fmt;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, AUTHORIZATION};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use unseenarr_core::http::{MAX_RESPONSE_BYTES, OutboundClient, UrlError};

mod ollama;
mod openai;

pub use ollama::OllamaClient;
pub use openai::OpenAiCompatibleClient;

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
            Self::Unavailable(reason) => write!(f, "the provider is not available: {reason}"),
        }
    }
}

impl std::error::Error for ProviderError {}

impl From<UrlError> for ProviderError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

/// Where a provider sends the assistant's reply deltas while streaming.
pub type DeltaSender = UnboundedSender<String>;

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
            let _ = deltas.send(reply);
        }
        Ok(())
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

pub(crate) fn request(
    http: &OutboundClient,
    base_url: &str,
    api_key: Option<&str>,
    method: reqwest::Method,
    path: &str,
) -> Result<reqwest::RequestBuilder, ProviderError> {
    let url = format!("{base_url}{path}");
    let request = http
        .request(method, &url)?
        .header(ACCEPT, "application/json");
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

/// Drains complete lines from `buffer`, keeping any unfinished tail.
pub(crate) fn take_lines(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
        let mut line: Vec<u8> = buffer.drain(..=position).collect();
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        lines.push(String::from_utf8_lossy(&line).into_owned());
    }
    lines
}

pub(crate) fn invalid_answer() -> ProviderError {
    ProviderError::Unavailable("the answer was not valid JSON".to_owned())
}

pub(crate) fn missing_reply() -> ProviderError {
    ProviderError::Unavailable("the answer held no assistant message".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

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
