//! The OpenAI-compatible provider client: `GET /models` for the test button
//! and `POST /chat/completions` for chat.

use std::fmt;

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use unseenarr_core::http::OutboundClient;

use crate::{
    ChatMessage, Provider, ProviderError, ProviderTest, answer, invalid_answer, missing_reply,
    read_answer, request, wire_messages,
};

pub struct OpenAiCompatibleClient {
    http: OutboundClient,
    base_url: String,
    api_key: Option<String>,
    model: String,
}

impl fmt::Debug for OpenAiCompatibleClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatibleClient")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct ModelsAnswer {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

#[derive(Deserialize)]
struct ChatAnswer {
    #[serde(default)]
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Option<AssistantMessage>,
}

#[derive(Deserialize)]
struct AssistantMessage {
    content: Option<String>,
}

impl OpenAiCompatibleClient {
    /// `base_url` is the OpenAI-compatible API root, for example
    /// `https://api.openai.com/v1`.
    pub fn new(http: OutboundClient, base_url: &str, api_key: Option<&str>, model: &str) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.filter(|key| !key.is_empty()).map(str::to_owned),
            model: model.to_owned(),
        }
    }
}

#[async_trait]
impl Provider for OpenAiCompatibleClient {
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
            "/chat/completions",
        )?
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string());
        let response = answer(request).await?;
        let bytes = read_answer(response).await?;
        let answer: ChatAnswer = serde_json::from_slice(&bytes).map_err(|_| invalid_answer())?;
        answer
            .choices
            .into_iter()
            .find_map(|choice| choice.message.and_then(|message| message.content))
            .ok_or_else(missing_reply)
    }

    async fn test(&self) -> Result<ProviderTest, ProviderError> {
        let request = request(
            &self.http,
            &self.base_url,
            self.api_key.as_deref(),
            reqwest::Method::GET,
            "/models",
        )?;
        let response = answer(request).await?;
        let bytes = read_answer(response).await?;
        let answer: ModelsAnswer = serde_json::from_slice(&bytes).map_err(|_| invalid_answer())?;
        let models = answer
            .data
            .into_iter()
            .map(|model| model.id)
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>();
        if !models.iter().any(|id| id == &self.model) {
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

    fn client(server: &MockServer, key: Option<&str>, model: &str) -> OpenAiCompatibleClient {
        OpenAiCompatibleClient::new(
            OutboundClient::new().unwrap(),
            &format!("{}/v1", server.uri()),
            key,
            model,
        )
    }

    #[tokio::test]
    async fn test_checks_the_key_and_lists_the_configured_model() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", "Bearer secret-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{ "id": "gpt-test" }, { "id": "other" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let result = client(&server, Some("secret-key"), "gpt-test")
            .test()
            .await
            .unwrap();
        assert_eq!(
            result,
            ProviderTest {
                model: "gpt-test".into(),
                models: 2
            }
        );
    }

    #[tokio::test]
    async fn test_reports_a_missing_model_and_a_refused_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{ "id": "other" }]
            })))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "gpt-test").test().await,
            Err(ProviderError::ModelMissing("gpt-test".into()))
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, Some("bad"), "gpt-test").test().await,
            Err(ProviderError::Unauthorized)
        );
    }

    #[tokio::test]
    async fn test_rejects_an_answer_without_data_and_skips_empty_ids() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "gpt-test").test().await,
            Err(invalid_answer())
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{ "id": "" }, { "id": "gpt-test" }]
            })))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "gpt-test").test().await,
            Ok(ProviderTest {
                model: "gpt-test".into(),
                models: 1
            })
        );
    }

    #[tokio::test]
    async fn an_answer_over_the_size_limit_is_refused() {
        let server = MockServer::start().await;
        let body = vec![b'x'; unseenarr_core::http::MAX_RESPONSE_BYTES + 1];
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
        let error = client(&server, None, "gpt-test").test().await.unwrap_err();
        assert!(matches!(error, ProviderError::Unavailable(_)), "{error}");
    }

    #[tokio::test]
    async fn chat_reads_the_assistant_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("authorization", "Bearer secret-key"))
            .and(body_json(json!({
                "model": "gpt-test",
                "messages": [
                    { "role": "system", "content": "be brief" },
                    { "role": "user", "content": "hello" }
                ],
                "stream": false
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{ "message": { "role": "assistant", "content": "hi" } }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let reply = client(&server, Some("secret-key"), "gpt-test")
            .chat(&[ChatMessage::system("be brief"), ChatMessage::user("hello")])
            .await
            .unwrap();
        assert_eq!(reply, "hi");
    }

    #[tokio::test]
    async fn a_blocked_url_is_refused_before_a_request() {
        let client = OpenAiCompatibleClient::new(
            OutboundClient::new().unwrap(),
            "http://169.254.169.254/v1",
            None,
            "gpt-test",
        );
        assert_eq!(
            client.test().await,
            Err(ProviderError::Url(unseenarr_core::http::UrlError::Address))
        );
    }
}
