//! The Ollama provider client: `GET /api/tags` for the test button and
//! `POST /api/chat` for chat.

use std::fmt;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde::Deserialize;
use unseenarr_core::http::OutboundClient;

use crate::{
    ChatMessage, Provider, ProviderError, ProviderTest, invalid_answer, missing_reply,
    request_failed, status_failed, wire_messages,
};

pub struct OllamaClient {
    http: OutboundClient,
    base_url: String,
    api_key: Option<String>,
    model: String,
}

impl fmt::Debug for OllamaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OllamaClient")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TagsAnswer {
    #[serde(default)]
    models: Vec<TagEntry>,
}

#[derive(Deserialize)]
struct TagEntry {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct ChatAnswer {
    message: Option<ChatMessageAnswer>,
}

#[derive(Deserialize)]
struct ChatMessageAnswer {
    content: Option<String>,
}

impl OllamaClient {
    /// `base_url` is the Ollama root, for example `http://ollama:11434`.
    pub fn new(http: OutboundClient, base_url: &str, api_key: Option<&str>, model: &str) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.filter(|key| !key.is_empty()).map(str::to_owned),
            model: model.to_owned(),
        }
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder, ProviderError> {
        let url = format!("{}{path}", self.base_url);
        let request = self
            .http
            .request(method, &url)?
            .header(ACCEPT, "application/json");
        let request = match &self.api_key {
            Some(key) => request.header(AUTHORIZATION, format!("Bearer {key}")),
            None => request,
        };
        Ok(request)
    }

    async fn answer(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, ProviderError> {
        let response = request.send().await.map_err(request_failed)?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(status_failed(response.status()))
        }
    }

    fn offers(&self, name: &str) -> bool {
        name == self.model
            || name
                .strip_prefix(&self.model)
                .is_some_and(|rest| rest.starts_with(':'))
    }
}

#[async_trait]
impl Provider for OllamaClient {
    async fn chat(&self, messages: &[ChatMessage]) -> Result<String, ProviderError> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": wire_messages(messages),
            "stream": false,
        });
        let request = self
            .request(reqwest::Method::POST, "/api/chat")?
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string());
        let response = self.answer(request).await?;
        let bytes = response.bytes().await.map_err(request_failed)?;
        let answer: ChatAnswer = serde_json::from_slice(&bytes).map_err(|_| invalid_answer())?;
        answer
            .message
            .and_then(|message| message.content)
            .ok_or_else(missing_reply)
    }

    async fn test(&self) -> Result<ProviderTest, ProviderError> {
        let request = self.request(reqwest::Method::GET, "/api/tags")?;
        let response = self.answer(request).await?;
        let bytes = response.bytes().await.map_err(request_failed)?;
        let answer: TagsAnswer = serde_json::from_slice(&bytes).map_err(|_| invalid_answer())?;
        let models = answer
            .models
            .into_iter()
            .map(|model| model.name)
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>();
        if !models.iter().any(|name| self.offers(name)) {
            return Err(ProviderError::ModelMissing(self.model.clone()));
        }
        Ok(ProviderTest {
            model: self.model.clone(),
            models: models.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use unseenarr_core::http::OutboundClient;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn client(server: &MockServer, key: Option<&str>, model: &str) -> OllamaClient {
        OllamaClient::new(OutboundClient::new().unwrap(), &server.uri(), key, model)
    }

    #[tokio::test]
    async fn test_accepts_the_latest_tag_of_the_configured_model() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .and(header("authorization", "Bearer local-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [{ "name": "other:latest" }, { "name": "llama3.2:latest" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let result = client(&server, Some("local-key"), "llama3.2")
            .test()
            .await
            .unwrap();
        assert_eq!(
            result,
            ProviderTest {
                model: "llama3.2".into(),
                models: 2
            }
        );
    }

    #[tokio::test]
    async fn test_reports_a_missing_model() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [{ "name": "other:latest" }]
            })))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "llama3.2").test().await,
            Err(ProviderError::ModelMissing("llama3.2".into()))
        );
    }

    #[tokio::test]
    async fn chat_reads_the_assistant_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_json(json!({
                "model": "llama3.2",
                "messages": [{ "role": "user", "content": "hello" }],
                "stream": false
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "message": { "role": "assistant", "content": "hi" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let reply = client(&server, None, "llama3.2")
            .chat(&[ChatMessage::user("hello")])
            .await
            .unwrap();
        assert_eq!(reply, "hi");
    }

    #[tokio::test]
    async fn a_rate_limit_and_bad_answer_are_short_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "llama3.2").test().await,
            Err(ProviderError::RateLimited)
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_string("secret-raw-body"))
            .mount(&server)
            .await;
        let error = client(&server, None, "llama3.2").test().await.unwrap_err();
        assert!(!error.to_string().contains("secret-raw-body"), "{error}");
    }
}
