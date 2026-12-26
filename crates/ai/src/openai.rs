//! The OpenAI-compatible provider client: `GET /models` for the test button
//! and `POST /chat/completions` for chat and tool calls.

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use serde_json::{Value, json};
use tools::ToolDef;
use unseenarr_core::http::OutboundClient;

use crate::{
    ChatMessage, DeltaSender, Message, Provider, ProviderError, ProviderReplyError, ProviderTest,
    TokenUsage, ToolCall, ToolReply, answer, invalid_answer, missing_reply, next_chunk,
    provider_error, read_answer, request, request_failed, status_failed, stream_request,
    stream_truncated, take_lines, wire_messages, wire_tools,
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

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
    object_arguments: Option<Value>,
}

#[derive(Default)]
struct ToolCallAccumulator {
    order: Vec<usize>,
    calls: BTreeMap<usize, PartialCall>,
}

impl ToolCallAccumulator {
    fn add(&mut self, index: Option<usize>, value: &Value) {
        self.add_at(index, value, false);
    }

    fn add_complete(&mut self, value: &Value) {
        self.add_at(None, value, true);
    }

    fn add_at(&mut self, index: Option<usize>, value: &Value, standalone: bool) {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let name = value
            .pointer("/function/name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let slot = match index {
            _ if standalone => self.next_index(),
            Some(index) => {
                if self
                    .calls
                    .get(&index)
                    .is_some_and(|entry| conflicts(entry, id, name))
                {
                    self.next_index()
                } else {
                    index
                }
            }
            None => self.implicit_index(id, name),
        };
        if !self.calls.contains_key(&slot) {
            self.order.push(slot);
            self.calls.insert(slot, PartialCall::default());
        }
        let Some(entry) = self.calls.get_mut(&slot) else {
            return;
        };
        if entry.id.is_empty()
            && let Some(id) = id
        {
            entry.id = id.to_owned();
        }
        if entry.name.is_empty()
            && let Some(name) = name
        {
            entry.name = name.to_owned();
        }
        let Some(function) = value.get("function") else {
            return;
        };
        if let Some(arguments) = function.get("arguments") {
            match arguments {
                Value::String(fragment) => entry.arguments.push_str(fragment),
                Value::Null => {}
                other => entry.object_arguments = Some(other.clone()),
            }
        }
    }

    fn next_index(&self) -> usize {
        self.calls.keys().next_back().map_or(0, |index| index + 1)
    }

    fn implicit_index(&self, id: Option<&str>, name: Option<&str>) -> usize {
        if let Some(id) = id {
            if let Some((&index, _)) = self.calls.iter().find(|(_, entry)| entry.id == id) {
                return index;
            }
            if let Some(name) = name
                && let Some((&index, entry)) = self
                    .calls
                    .iter()
                    .rev()
                    .find(|(_, entry)| entry.id.is_empty() && entry.name == name)
                && !entry.arguments_complete()
            {
                return index;
            }
            return self.next_index();
        }
        if let Some(name) = name {
            if let Some((&index, entry)) = self
                .calls
                .iter()
                .rev()
                .find(|(_, entry)| entry.name == name)
                && !entry.arguments_complete()
            {
                return index;
            }
            return self.next_index();
        }
        self.order
            .last()
            .copied()
            .unwrap_or_else(|| self.next_index())
    }

    fn finish(&self) -> Vec<ToolCall> {
        self.order
            .iter()
            .filter_map(|index| {
                let part = self.calls.get(index)?;
                let arguments = match &part.object_arguments {
                    Some(value) => value.clone(),
                    None => {
                        let trimmed = part.arguments.trim();
                        if trimmed.is_empty() {
                            json!({})
                        } else {
                            serde_json::from_str(trimmed)
                                .unwrap_or_else(|_| Value::String(part.arguments.clone()))
                        }
                    }
                };
                Some(ToolCall {
                    id: if part.id.is_empty() {
                        format!("call_{index}")
                    } else {
                        part.id.clone()
                    },
                    name: part.name.clone(),
                    arguments,
                })
            })
            .collect()
    }
}

fn conflicts(entry: &PartialCall, id: Option<&str>, name: Option<&str>) -> bool {
    let id_conflict = id.is_some_and(|id| !entry.id.is_empty() && entry.id != id);
    let name_conflict = name.is_some_and(|name| !entry.name.is_empty() && entry.name != name);
    id_conflict || name_conflict
}

impl PartialCall {
    fn arguments_complete(&self) -> bool {
        if self.object_arguments.is_some() {
            return true;
        }
        let trimmed = self.arguments.trim();
        !trimmed.is_empty() && serde_json::from_str::<Value>(trimmed).is_ok()
    }
}

#[derive(Default)]
struct StreamState {
    content: String,
    saw_content: bool,
    saw_data: bool,
    saw_finish: bool,
    calls: ToolCallAccumulator,
    usage: TokenUsage,
}

struct StreamedReply {
    content: String,
    tool_calls: Vec<ToolCall>,
    saw_content: bool,
    usage: TokenUsage,
}

enum StreamFailure {
    Provider(ProviderReplyError),
    Status(reqwest::StatusCode),
}

impl StreamFailure {
    fn into_provider(self) -> ProviderReplyError {
        match self {
            Self::Provider(failure) => failure,
            Self::Status(status) => {
                ProviderReplyError::new(status_failed(status), TokenUsage::default())
            }
        }
    }
}

impl From<ProviderError> for StreamFailure {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error.into())
    }
}

fn failed(error: ProviderError, state: &StreamState) -> StreamFailure {
    StreamFailure::Provider(ProviderReplyError::new(error, state.usage))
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

    async fn stream(
        &self,
        body: Value,
        deltas: DeltaSender,
    ) -> Result<StreamedReply, StreamFailure> {
        let request = stream_request(
            &self.http,
            &self.base_url,
            self.api_key.as_deref(),
            reqwest::Method::POST,
            "/chat/completions",
        )?
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string());
        let mut response = request
            .send()
            .await
            .map_err(|error| StreamFailure::from(request_failed(error)))?;
        if !response.status().is_success() {
            return Err(StreamFailure::Status(response.status()));
        }
        let mut buffer = Vec::new();
        let mut raw = Vec::new();
        let mut total = 0usize;
        let mut state = StreamState::default();
        let mut finished = false;
        while !finished {
            let Some(chunk) = next_chunk(&mut response)
                .await
                .map_err(|error| failed(error, &state))?
            else {
                break;
            };
            total += chunk.len();
            if total > unseenarr_core::http::MAX_RESPONSE_BYTES {
                return Err(failed(
                    ProviderError::Unavailable("the answer was too large".to_owned()),
                    &state,
                ));
            }
            buffer.extend_from_slice(&chunk);
            if !state.saw_data {
                raw.extend_from_slice(&chunk);
            }
            for line in take_lines(&mut buffer) {
                match openai_line(&line, &deltas, &mut state).await {
                    Ok(true) => {
                        finished = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(error) => return Err(failed(error, &state)),
                }
            }
            if state.saw_data && !raw.is_empty() {
                raw.clear();
            }
        }
        if !finished && !buffer.is_empty() {
            let tail = String::from_utf8_lossy(&buffer).into_owned();
            let tail = tail.trim();
            if !tail.is_empty() {
                match openai_line(tail, &deltas, &mut state).await {
                    Ok(true) => finished = true,
                    Ok(false) => {}
                    Err(error) => return Err(failed(error, &state)),
                }
            }
        }
        if !state.saw_data {
            if raw.iter().all(u8::is_ascii_whitespace) {
                return Err(failed(missing_reply(), &state));
            }
            let value: Value =
                serde_json::from_slice(&raw).map_err(|_| failed(invalid_answer(), &state))?;
            if let Err(error) = openai_value(&value, &deltas, &mut state).await {
                return Err(failed(error, &state));
            }
        } else if !finished && !state.saw_finish {
            return Err(failed(stream_truncated(), &state));
        }
        let calls = state.calls.finish();
        if !state.saw_content && calls.is_empty() {
            return Err(failed(missing_reply(), &state));
        }
        Ok(StreamedReply {
            content: state.content,
            tool_calls: calls,
            saw_content: state.saw_content,
            usage: state.usage,
        })
    }
}

async fn openai_line(
    line: &str,
    deltas: &DeltaSender,
    state: &mut StreamState,
) -> Result<bool, ProviderError> {
    let Some(data) = line.trim_start().strip_prefix("data:") else {
        return Ok(false);
    };
    let data = data.trim();
    if data.is_empty() {
        return Ok(false);
    }
    state.saw_data = true;
    if data == "[DONE]" {
        return Ok(true);
    }
    let value: serde_json::Value = serde_json::from_str(data).map_err(|_| invalid_answer())?;
    openai_value(&value, deltas, state).await?;
    Ok(false)
}

async fn openai_value(
    value: &Value,
    deltas: &DeltaSender,
    state: &mut StreamState,
) -> Result<(), ProviderError> {
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return Err(provider_error());
    }
    if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
        let input = usage
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if input > 0 || output > 0 {
            state.usage = TokenUsage { input, output };
        }
    }
    for choice in value
        .get("choices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if choice
            .get("finish_reason")
            .is_some_and(|reason| !reason.is_null())
        {
            state.saw_finish = true;
        }
        let (source, complete) = if let Some(delta) = choice.get("delta") {
            (delta, false)
        } else if let Some(message) = choice.get("message") {
            (message, true)
        } else {
            continue;
        };
        if let Some(content) = source.get("content").and_then(Value::as_str) {
            state.saw_content = true;
            if !content.is_empty() {
                state.content.push_str(content);
                let _ = deltas.send(content.to_owned()).await;
            }
        }
        if let Some(calls) = source.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                if complete {
                    state.calls.add_complete(call);
                } else {
                    let index = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .and_then(|value| usize::try_from(value).ok());
                    state.calls.add(index, call);
                }
            }
        }
    }
    Ok(())
}

fn wire_tool_messages(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| match message {
            Message::System(content) => json!({ "role": "system", "content": content }),
            Message::User(content) => json!({ "role": "user", "content": content }),
            Message::Assistant {
                content,
                tool_calls,
            } => {
                if tool_calls.is_empty() {
                    json!({ "role": "assistant", "content": content })
                } else {
                    json!({
                        "role": "assistant",
                        "content": content,
                        "tool_calls": tool_calls
                            .iter()
                            .map(|call| json!({
                                "id": call.id,
                                "type": "function",
                                "function": {
                                    "name": call.name,
                                    "arguments": serde_json::to_string(&call.arguments)
                                        .unwrap_or_else(|_| "{}".to_owned()),
                                }
                            }))
                            .collect::<Vec<_>>(),
                    })
                }
            }
            Message::Tool {
                call_id, content, ..
            } => json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": content,
            }),
        })
        .collect()
}

#[async_trait]
impl Provider for OpenAiCompatibleClient {
    async fn chat(&self, messages: &[ChatMessage]) -> Result<String, ProviderError> {
        let body = json!({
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
        let body = json!({
            "model": self.model,
            "messages": wire_messages(messages),
            "stream": true,
        });
        let reply = self
            .stream(body, deltas)
            .await
            .map_err(|failure| failure.into_provider().error)?;
        if !reply.saw_content {
            return Err(missing_reply());
        }
        Ok(())
    }

    async fn chat_stream_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolDef],
        deltas: DeltaSender,
    ) -> Result<ToolReply, ProviderReplyError> {
        let mut body = json!({
            "model": self.model,
            "messages": wire_tool_messages(messages),
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        if !tools.is_empty() {
            body["tools"] = json!(wire_tools(tools));
        }
        let reply = match self.stream(body.clone(), deltas.clone()).await {
            Err(StreamFailure::Status(
                reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            )) => {
                if let Some(object) = body.as_object_mut() {
                    object.remove("stream_options");
                }
                self.stream(body, deltas)
                    .await
                    .map_err(StreamFailure::into_provider)?
            }
            result => result.map_err(StreamFailure::into_provider)?,
        };
        Ok(ToolReply {
            content: reply.content,
            tool_calls: reply.tool_calls,
            usage: reply.usage,
        })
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
    use wiremock::matchers::{body_json, body_string_contains, header, method, path};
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

        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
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
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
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
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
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
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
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
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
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
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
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
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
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
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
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

    #[tokio::test]
    async fn chat_stream_with_tools_sends_schemas_and_collects_streamed_tool_calls() {
        let server = MockServer::start().await;
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "content": "Checking ",
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_abc",
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "{\"id\":" }
                            }]
                        }
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "function": { "arguments": "7}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
            ),
            "data: [DONE]\n\n".to_owned(),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(chunks))
            .expect(1)
            .mount(&server)
            .await;

        let tool = tools::catalog().get("get_movie").unwrap().clone();
        let messages = vec![Message::User("which movie is 7?".to_owned())];
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, Some("secret-key"), "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(reply.content, "Checking ");
        assert_eq!(
            reply.tool_calls,
            vec![ToolCall {
                id: "call_abc".into(),
                name: "get_movie".into(),
                arguments: json!({ "id": 7 }),
            }]
        );
        assert_eq!(deltas.try_recv().ok().as_deref(), Some("Checking "));

        let requests = server.received_requests().await.unwrap();
        let body = requests[0].body_json::<serde_json::Value>().unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "get_movie");
        assert!(body["tools"][0]["function"]["parameters"]["properties"]["id"].is_object());
        assert_eq!(
            body["messages"],
            json!([{ "role": "user", "content": "which movie is 7?" }])
        );
    }

    #[tokio::test]
    async fn chat_stream_with_tools_sends_tool_history_and_accepts_a_json_tool_reply() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_9",
                            "type": "function",
                            "function": { "name": "list_movies", "arguments": "{}" }
                        }]
                    }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = tools::catalog().get("list_movies").unwrap().clone();
        let messages = vec![
            Message::User("movies?".to_owned()),
            Message::Assistant {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call_1".into(),
                    name: "get_movie".into(),
                    arguments: json!({ "id": 7 }),
                }],
            },
            Message::Tool {
                call_id: "call_1".into(),
                name: "get_movie".into(),
                content: "quoted result".into(),
            },
        ];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].id, "call_9");
        assert_eq!(reply.tool_calls[0].name, "list_movies");

        let requests = server.received_requests().await.unwrap();
        let body = requests[0].body_json::<serde_json::Value>().unwrap();
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        let wire = &body["messages"];
        assert_eq!(wire[1]["role"], "assistant");
        assert_eq!(wire[1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(wire[1]["tool_calls"][0]["function"]["name"], "get_movie");
        let arguments = wire[1]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(arguments).unwrap(),
            json!({ "id": 7 })
        );
        assert_eq!(wire[2]["role"], "tool");
        assert_eq!(wire[2]["tool_call_id"], "call_1");
        assert_eq!(wire[2]["content"], "quoted result");
    }

    #[tokio::test]
    async fn chat_stream_with_tools_keeps_calls_without_an_index_apart() {
        let server = MockServer::start().await;
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "id": "call_a",
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "{\"id\":" }
                            }]
                        }
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "function": { "arguments": "7}" }
                            }]
                        }
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "id": "call_b",
                                "type": "function",
                                "function": { "name": "list_movies", "arguments": "{}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
            ),
            "data: [DONE]\n\n".to_owned(),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(chunks))
            .expect(1)
            .mount(&server)
            .await;

        let tool = tools::catalog().get("get_movie").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(
            reply.tool_calls,
            vec![
                ToolCall {
                    id: "call_a".into(),
                    name: "get_movie".into(),
                    arguments: json!({ "id": 7 }),
                },
                ToolCall {
                    id: "call_b".into(),
                    name: "list_movies".into(),
                    arguments: json!({}),
                },
            ]
        );
    }

    #[tokio::test]
    async fn chat_stream_with_tools_keeps_complete_message_calls_without_an_index_apart() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [
                            {
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "{\"id\":7}" }
                            },
                            {
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "{\"id\":7}" }
                            }
                        ]
                    }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = tools::catalog().get("get_movie").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(
            reply.tool_calls,
            vec![
                ToolCall {
                    id: "call_0".into(),
                    name: "get_movie".into(),
                    arguments: json!({ "id": 7 }),
                },
                ToolCall {
                    id: "call_1".into(),
                    name: "get_movie".into(),
                    arguments: json!({ "id": 7 }),
                },
            ]
        );
    }

    #[tokio::test]
    async fn chat_stream_with_tools_keeps_complete_unindexed_sse_calls_apart() {
        let server = MockServer::start().await;
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "{\"id\":7}" }
                            }]
                        }
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "{\"id\":7}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
            ),
            "data: [DONE]\n\n".to_owned(),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(chunks))
            .expect(1)
            .mount(&server)
            .await;

        let tool = tools::catalog().get("get_movie").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(
            reply.tool_calls,
            vec![
                ToolCall {
                    id: "call_0".into(),
                    name: "get_movie".into(),
                    arguments: json!({ "id": 7 }),
                },
                ToolCall {
                    id: "call_1".into(),
                    name: "get_movie".into(),
                    arguments: json!({ "id": 7 }),
                },
            ]
        );
    }

    #[tokio::test]
    async fn chat_stream_with_tools_joins_unindexed_argument_fragments() {
        let server = MockServer::start().await;
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "{\"id\":" }
                            }]
                        }
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "type": "function",
                                "function": { "name": "get_movie", "arguments": "7}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
            ),
            "data: [DONE]\n\n".to_owned(),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(chunks))
            .expect(1)
            .mount(&server)
            .await;

        let tool = tools::catalog().get("get_movie").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(
            reply.tool_calls,
            vec![ToolCall {
                id: "call_0".into(),
                name: "get_movie".into(),
                arguments: json!({ "id": 7 }),
            }]
        );
    }

    #[tokio::test]
    async fn chat_stream_with_tools_reads_reported_token_usage() {
        let server = MockServer::start().await;
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "list_movies", "arguments": "{}" }
                            }]
                        }
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 5 }
                })
            ),
            "data: [DONE]\n\n".to_owned(),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(chunks))
            .expect(1)
            .mount(&server)
            .await;
        let tool = tools::catalog().get("list_movies").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(
            reply.usage,
            TokenUsage {
                input: 12,
                output: 5
            }
        );
        let requests = server.received_requests().await.unwrap();
        let body = requests[0].body_json::<serde_json::Value>().unwrap();
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[tokio::test]
    async fn chat_stream_with_tools_retries_once_without_stream_options_on_400_and_422() {
        for status in [400u16, 422u16] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .and(body_string_contains("\"stream_options\""))
                .respond_with(ResponseTemplate::new(status))
                .with_priority(1)
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({ "choices": [{ "delta": { "content": "ok" } }] })
                )))
                .with_priority(2)
                .expect(1)
                .mount(&server)
                .await;

            let tool = tools::catalog().get("list_movies").unwrap().clone();
            let messages = vec![Message::User("movies?".to_owned())];
            let (sender, _deltas) = tokio::sync::mpsc::channel(64);
            let reply = client(&server, None, "gpt-test")
                .chat_stream_with_tools(&messages, &[tool], sender)
                .await
                .unwrap();
            assert_eq!(reply.content, "ok");
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            let first = requests[0].body_json::<serde_json::Value>().unwrap();
            let second = requests[1].body_json::<serde_json::Value>().unwrap();
            assert_eq!(first["stream_options"]["include_usage"], true);
            assert!(second.get("stream_options").is_none(), "{second}");
        }
    }

    #[tokio::test]
    async fn chat_stream_with_tools_reports_usage_seen_before_a_truncated_stream() {
        let server = MockServer::start().await;
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({ "choices": [{ "delta": { "content": "partial" } }] })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 5 }
                })
            ),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(chunks))
            .mount(&server)
            .await;
        let tool = tools::catalog().get("list_movies").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let failure = client(&server, None, "gpt-test")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap_err();
        assert_eq!(failure.error, stream_truncated());
        assert_eq!(
            failure.usage,
            TokenUsage {
                input: 12,
                output: 5
            }
        );
    }
}
