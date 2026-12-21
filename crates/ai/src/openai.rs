//! The OpenAI-compatible provider client: `GET /models` for the test button
//! and `POST /chat/completions` for chat.

use std::fmt;

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use unseenarr_core::http::OutboundClient;

use crate::{
    ChatMessage, DeltaSender, Provider, ProviderError, ProviderTest, answer, invalid_answer,
    missing_reply, next_chunk, provider_error, read_answer, request, stream_request,
    stream_truncated, take_lines, wire_messages,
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
    #[serde(default)]
    error: Option<serde_json::Value>,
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

fn openai_line(
    line: &str,
    deltas: &DeltaSender,
    saw_data: &mut bool,
    saw_content: &mut bool,
    saw_finish: &mut bool,
) -> Result<bool, ProviderError> {
    let Some(data) = line.trim_start().strip_prefix("data:") else {
        return Ok(false);
    };
    let data = data.trim();
    if data.is_empty() {
        return Ok(false);
    }
    *saw_data = true;
    if data == "[DONE]" {
        return Ok(true);
    }
    let value: serde_json::Value = serde_json::from_str(data).map_err(|_| invalid_answer())?;
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return Err(provider_error());
    }
    for choice in value
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        if choice
            .get("finish_reason")
            .is_some_and(|reason| !reason.is_null())
        {
            *saw_finish = true;
        }
        let content = choice
            .pointer("/delta/content")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                choice
                    .pointer("/message/content")
                    .and_then(serde_json::Value::as_str)
            });
        if let Some(content) = content {
            *saw_content = true;
            if !content.is_empty() {
                let _ = deltas.send(content.to_owned());
            }
        }
    }
    Ok(false)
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
        if answer.error.is_some() {
            return Err(provider_error());
        }
        answer
            .choices
            .into_iter()
            .find_map(|choice| choice.message.and_then(|message| message.content))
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
        let request = stream_request(
            &self.http,
            &self.base_url,
            self.api_key.as_deref(),
            reqwest::Method::POST,
            "/chat/completions",
        )?
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string());
        let mut response = answer(request).await?;
        let mut buffer = Vec::new();
        let mut raw = Vec::new();
        let mut total = 0usize;
        let mut saw_data = false;
        let mut saw_content = false;
        let mut saw_finish = false;
        let mut finished = false;
        while !finished {
            let Some(chunk) = next_chunk(&mut response).await? else {
                break;
            };
            total += chunk.len();
            if total > unseenarr_core::http::MAX_RESPONSE_BYTES {
                return Err(ProviderError::Unavailable(
                    "the answer was too large".to_owned(),
                ));
            }
            buffer.extend_from_slice(&chunk);
            if !saw_data {
                raw.extend_from_slice(&chunk);
            }
            for line in take_lines(&mut buffer) {
                if openai_line(
                    &line,
                    &deltas,
                    &mut saw_data,
                    &mut saw_content,
                    &mut saw_finish,
                )? {
                    finished = true;
                    break;
                }
            }
            if saw_data && !raw.is_empty() {
                raw.clear();
            }
        }
        if !finished && !buffer.is_empty() {
            let tail = String::from_utf8_lossy(&buffer).into_owned();
            let tail = tail.trim();
            if !tail.is_empty()
                && openai_line(
                    tail,
                    &deltas,
                    &mut saw_data,
                    &mut saw_content,
                    &mut saw_finish,
                )?
            {
                finished = true;
            }
        }
        if !saw_data {
            if raw.iter().all(u8::is_ascii_whitespace) {
                return Err(missing_reply());
            }
            let answer: ChatAnswer = serde_json::from_slice(&raw).map_err(|_| invalid_answer())?;
            if answer.error.is_some() {
                return Err(provider_error());
            }
            let content = answer
                .choices
                .into_iter()
                .find_map(|choice| choice.message.and_then(|message| message.content))
                .ok_or_else(missing_reply)?;
            let _ = deltas.send(content);
            return Ok(());
        }
        if !finished && !saw_finish {
            return Err(stream_truncated());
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
    async fn chat_stream_reads_sse_deltas_and_finishes_on_done() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "gpt-test",
                "messages": [{ "role": "user", "content": "hello" }],
                "stream": true
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n                 data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n                 data: [DONE]\n\n",
            ))
            .expect(1)
            .mount(&server)
            .await;

        let (sender, mut deltas) = tokio::sync::mpsc::unbounded_channel();
        client(&server, None, "gpt-test")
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
    async fn chat_stream_rejects_a_stream_without_content() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        let (sender, _deltas) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(
            client(&server, None, "gpt-test")
                .chat_stream(&[ChatMessage::user("hello")], sender)
                .await,
            Err(missing_reply())
        );
    }

    #[tokio::test]
    async fn chat_reports_a_json_error_field() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": { "message": "bad key" }
            })))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "gpt-test")
                .chat(&[ChatMessage::user("hello")])
                .await,
            Err(provider_error())
        );
    }

    #[tokio::test]
    async fn chat_stream_ignores_a_null_error_and_accepts_a_finish_reason() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "data: {\"error\":null,\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\n",
            ))
            .mount(&server)
            .await;
        let (sender, mut deltas) = tokio::sync::mpsc::unbounded_channel();
        client(&server, None, "gpt-test")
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
    async fn chat_stream_reports_a_mid_stream_error_object() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\ndata: {\"error\":{\"message\":\"overloaded\"}}\n\n",
            ))
            .mount(&server)
            .await;
        let (sender, mut deltas) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(
            client(&server, None, "gpt-test")
                .chat_stream(&[ChatMessage::user("hello")], sender)
                .await,
            Err(provider_error())
        );
        assert_eq!(deltas.try_recv().ok().as_deref(), Some("Hel"));
    }

    #[tokio::test]
    async fn chat_stream_rejects_a_truncated_stream() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n"),
            )
            .mount(&server)
            .await;
        let (sender, _deltas) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(
            client(&server, None, "gpt-test")
                .chat_stream(&[ChatMessage::user("hello")], sender)
                .await,
            Err(stream_truncated())
        );
    }

    #[tokio::test]
    async fn chat_stream_falls_back_to_a_non_streaming_json_answer() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{ "message": { "role": "assistant", "content": "hi" } }]
            })))
            .mount(&server)
            .await;
        let (sender, mut deltas) = tokio::sync::mpsc::unbounded_channel();
        client(&server, None, "gpt-test")
            .chat_stream(&[ChatMessage::user("hello")], sender)
            .await
            .unwrap();
        assert_eq!(deltas.try_recv().ok().as_deref(), Some("hi"));
    }

    #[tokio::test]
    async fn chat_stream_reports_a_json_error_in_the_fallback() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": { "message": "bad key" }
            })))
            .mount(&server)
            .await;
        let (sender, _deltas) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(
            client(&server, None, "gpt-test")
                .chat_stream(&[ChatMessage::user("hello")], sender)
                .await,
            Err(provider_error())
        );
    }

    #[tokio::test]
    async fn chat_stream_reassembles_utf8_split_across_chunks() {
        let line = format!(
            "data: {}\n\n",
            json!({ "choices": [{ "delta": { "content": "café" } }] })
        );
        let bytes = line.as_bytes();
        let split = bytes.iter().position(|byte| *byte == 0xC3).unwrap() + 1;
        let base = crate::chunked_server(vec![
            bytes[..split].to_vec(),
            bytes[split..].to_vec(),
            b"data: [DONE]\n\n".to_vec(),
        ])
        .await;
        let client =
            OpenAiCompatibleClient::new(OutboundClient::new().unwrap(), &base, None, "gpt-test");
        let (sender, mut deltas) = tokio::sync::mpsc::unbounded_channel();
        client
            .chat_stream(&[ChatMessage::user("hello")], sender)
            .await
            .unwrap();
        let mut reply = String::new();
        while let Ok(delta) = deltas.try_recv() {
            reply.push_str(&delta);
        }
        assert_eq!(reply, "café");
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
