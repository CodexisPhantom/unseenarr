//! The Ollama provider client: `GET /api/tags` for the test button and
//! `POST /api/chat` for chat.

use std::fmt;

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use unseenarr_core::http::OutboundClient;

use crate::{
    ChatMessage, DeltaSender, Provider, ProviderError, ProviderTest, answer, invalid_answer,
    missing_reply, read_answer, request, request_failed, take_lines, wire_messages,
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

    fn offers(&self, name: &str) -> bool {
        name == self.model
            || name
                .strip_prefix(&self.model)
                .is_some_and(|rest| rest.starts_with(':'))
    }
}

fn ollama_line(
    line: &str,
    deltas: &DeltaSender,
    saw_content: &mut bool,
    saw_done: &mut bool,
) -> Result<bool, ProviderError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(false);
    }
    let value: serde_json::Value = serde_json::from_str(line).map_err(|_| invalid_answer())?;
    if value.get("error").is_some() {
        return Err(ProviderError::Unavailable(
            "the provider returned an error".to_owned(),
        ));
    }
    if let Some(content) = value
        .pointer("/message/content")
        .and_then(serde_json::Value::as_str)
    {
        *saw_content = true;
        if !content.is_empty() {
            let _ = deltas.send(content.to_owned());
        }
    }
    if value.get("done").and_then(serde_json::Value::as_bool) == Some(true) {
        *saw_done = true;
        return Ok(true);
    }
    Ok(false)
}

#[async_trait]
impl Provider for OllamaClient {
    async fn chat(&self, messages: &[ChatMessage]) -> Result<String, ProviderError> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": wire_messages(messages),
            "stream": false,
        });
        let request = request(
            &self.http,
            &self.base_url,
            self.api_key.as_deref(),
            reqwest::Method::POST,
            "/api/chat",
        )?
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string());
        let response = answer(request).await?;
        let bytes = read_answer(response).await?;
        let answer: ChatAnswer = serde_json::from_slice(&bytes).map_err(|_| invalid_answer())?;
        answer
            .message
            .and_then(|message| message.content)
            .ok_or_else(missing_reply)
    }

    async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        deltas: DeltaSender,
    ) -> Result<(), ProviderError> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": wire_messages(messages),
            "stream": true,
        });
        let request = request(
            &self.http,
            &self.base_url,
            self.api_key.as_deref(),
            reqwest::Method::POST,
            "/api/chat",
        )?
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string());
        let mut response = answer(request).await?;
        let mut buffer = Vec::new();
        let mut total = 0usize;
        let mut saw_content = false;
        let mut saw_done = false;
        loop {
            let Some(chunk) = response.chunk().await.map_err(request_failed)? else {
                break;
            };
            total += chunk.len();
            if total > unseenarr_core::http::MAX_RESPONSE_BYTES {
                return Err(ProviderError::Unavailable(
                    "the answer was too large".to_owned(),
                ));
            }
            buffer.extend_from_slice(&chunk);
            for line in take_lines(&mut buffer) {
                if ollama_line(&line, &deltas, &mut saw_content, &mut saw_done)? {
                    break;
                }
            }
            if saw_done {
                break;
            }
        }
        if !saw_done && !buffer.is_empty() {
            let tail = String::from_utf8_lossy(&buffer).into_owned();
            let tail = tail.trim();
            if !tail.is_empty() {
                let _ = ollama_line(tail, &deltas, &mut saw_content, &mut saw_done)?;
            }
        }
        if !saw_content {
            return Err(missing_reply());
        }
        Ok(())
    }

    async fn test(&self) -> Result<ProviderTest, ProviderError> {
        let request = request(
            &self.http,
            &self.base_url,
            self.api_key.as_deref(),
            reqwest::Method::GET,
            "/api/tags",
        )?;
        let response = answer(request).await?;
        let bytes = read_answer(response).await?;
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
    async fn test_rejects_an_answer_without_models() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "llama3.2").test().await,
            Err(invalid_answer())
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
    async fn chat_stream_reads_ndjson_deltas_until_done() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_json(json!({
                "model": "llama3.2",
                "messages": [{ "role": "user", "content": "hello" }],
                "stream": true
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "{\"message\":{\"content\":\"Hel\"},\"done\":false}\n                 {\"message\":{\"content\":\"lo\"},\"done\":false}\n                 {\"message\":{\"content\":\"\"},\"done\":true}\n",
            ))
            .expect(1)
            .mount(&server)
            .await;

        let (sender, mut deltas) = tokio::sync::mpsc::unbounded_channel();
        client(&server, None, "llama3.2")
            .chat_stream(&[ChatMessage::user("hello")], sender)
            .await
            .unwrap();
        let mut reply = String::new();
        while let Ok(delta) = deltas.try_recv() {
            reply.push_str(&delta);
        }
        assert_eq!(reply, "Hello");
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
