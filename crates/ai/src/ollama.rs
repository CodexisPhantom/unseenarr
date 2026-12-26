//! The Ollama provider client: `GET /api/tags` for the test button and
//! `POST /api/chat` for chat and tool calls.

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
    provider_error, read_answer, request, stream_request, stream_truncated, take_lines,
    wire_messages, wire_tools,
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
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ChatMessageAnswer {
    content: Option<String>,
}

#[derive(Default)]
struct StreamState {
    content: String,
    saw_content: bool,
    saw_done: bool,
    calls: Vec<ToolCall>,
    usage: TokenUsage,
}

struct StreamedReply {
    content: String,
    tool_calls: Vec<ToolCall>,
    saw_content: bool,
    usage: TokenUsage,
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

    async fn stream(
        &self,
        body: Value,
        deltas: DeltaSender,
    ) -> Result<StreamedReply, ProviderReplyError> {
        let request = stream_request(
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
        let mut state = StreamState::default();
        loop {
            let chunk = match next_chunk(&mut response).await {
                Ok(chunk) => chunk,
                Err(error) => return Err(ProviderReplyError::new(error, state.usage)),
            };
            let Some(chunk) = chunk else {
                break;
            };
            total += chunk.len();
            if total > unseenarr_core::http::MAX_RESPONSE_BYTES {
                return Err(ProviderReplyError::new(
                    ProviderError::Unavailable("the answer was too large".to_owned()),
                    state.usage,
                ));
            }
            buffer.extend_from_slice(&chunk);
            for line in take_lines(&mut buffer) {
                if let Err(error) = ollama_line(&line, &deltas, &mut state).await {
                    return Err(ProviderReplyError::new(error, state.usage));
                }
            }
            if state.saw_done {
                break;
            }
        }
        if !state.saw_done && !buffer.is_empty() {
            let tail = String::from_utf8_lossy(&buffer).into_owned();
            let tail = tail.trim();
            if !tail.is_empty()
                && let Err(error) = ollama_line(tail, &deltas, &mut state).await
            {
                return Err(ProviderReplyError::new(error, state.usage));
            }
        }
        if !state.saw_done {
            return Err(ProviderReplyError::new(stream_truncated(), state.usage));
        }
        if !state.saw_content && state.calls.is_empty() {
            return Err(ProviderReplyError::new(missing_reply(), state.usage));
        }
        Ok(StreamedReply {
            content: state.content,
            tool_calls: state.calls,
            saw_content: state.saw_content,
            usage: state.usage,
        })
    }
}

fn ollama_arguments(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                json!({})
            } else {
                serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(text.clone()))
            }
        }
        Some(Value::Null) | None => json!({}),
        Some(other) => other.clone(),
    }
}

fn ollama_tool_call(position: usize, value: &Value) -> Option<ToolCall> {
    let function = value.get("function")?;
    let name = function
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let arguments = ollama_arguments(function.get("arguments"));
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("ollama_{position}"));
    Some(ToolCall {
        id,
        name,
        arguments,
    })
}

async fn ollama_line(
    line: &str,
    deltas: &DeltaSender,
    state: &mut StreamState,
) -> Result<bool, ProviderError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(false);
    }
    let value: Value = serde_json::from_str(line).map_err(|_| invalid_answer())?;
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return Err(provider_error());
    }
    if let Some(content) = value.pointer("/message/content").and_then(Value::as_str) {
        state.saw_content = true;
        if !content.is_empty() {
            state.content.push_str(content);
            let _ = deltas.send(content.to_owned()).await;
        }
    }
    if let Some(calls) = value
        .pointer("/message/tool_calls")
        .and_then(Value::as_array)
    {
        let base = state.calls.len();
        for (position, call) in calls.iter().enumerate() {
            if let Some(parsed) = ollama_tool_call(base + position, call) {
                state.calls.push(parsed);
            }
        }
    }
    if value.get("done").and_then(Value::as_bool) == Some(true) {
        let input = value
            .get("prompt_eval_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = value.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
        if input > 0 || output > 0 {
            state.usage = TokenUsage { input, output };
        }
        state.saw_done = true;
        return Ok(true);
    }
    Ok(false)
}

fn arguments_object(arguments: &Value) -> Value {
    if arguments.is_object() {
        arguments.clone()
    } else {
        json!({})
    }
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
                                "function": {
                                    "name": call.name,
                                    "arguments": arguments_object(&call.arguments),
                                }
                            }))
                            .collect::<Vec<_>>(),
                    })
                }
            }
            Message::Tool { name, content, .. } => json!({
                "role": "tool",
                "content": content,
                "tool_name": name,
            }),
        })
        .collect()
}

#[async_trait]
impl Provider for OllamaClient {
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
            "/api/chat",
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
            .message
            .and_then(|message| message.content)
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
            .map_err(|failure| failure.error)?;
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
        });
        if !tools.is_empty() {
            body["tools"] = json!(wire_tools(tools));
        }
        let reply = self.stream(body, deltas).await?;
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

        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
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
    async fn chat_reports_a_json_error_field() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": "model not found"
            })))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, None, "llama3.2")
                .chat(&[ChatMessage::user("hello")])
                .await,
            Err(provider_error())
        );
    }

    #[tokio::test]
    async fn chat_stream_accepts_a_null_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "{\"error\":null,\"message\":{\"content\":\"hi\"},\"done\":false}\n{\"done\":true}\n",
            ))
            .mount(&server)
            .await;
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
        client(&server, None, "llama3.2")
            .chat_stream(&[ChatMessage::user("hello")], sender)
            .await
            .unwrap();
        assert_eq!(deltas.try_recv().ok().as_deref(), Some("hi"));
    }

    #[tokio::test]
    async fn chat_stream_reports_a_mid_stream_error_object() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "{\"message\":{\"content\":\"Hel\"},\"done\":false}\n{\"error\":\"overloaded\"}\n",
            ))
            .mount(&server)
            .await;
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
        assert_eq!(
            client(&server, None, "llama3.2")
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
            .and(path("/api/chat"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("{\"message\":{\"content\":\"Hel\"},\"done\":false}\n"),
            )
            .mount(&server)
            .await;
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        assert_eq!(
            client(&server, None, "llama3.2")
                .chat_stream(&[ChatMessage::user("hello")], sender)
                .await,
            Err(stream_truncated())
        );
    }

    #[tokio::test]
    async fn chat_stream_reassembles_utf8_split_across_chunks() {
        let line = format!(
            "{}\n",
            json!({ "message": { "content": "café" }, "done": false })
        );
        let bytes = line.as_bytes();
        let split = bytes.iter().position(|byte| *byte == 0xC3).unwrap() + 1;
        let base = crate::chunked_server(vec![
            bytes[..split].to_vec(),
            bytes[split..].to_vec(),
            b"{\"done\":true}\n".to_vec(),
        ])
        .await;
        let client = OllamaClient::new(
            OutboundClient::new().unwrap(),
            base.trim_end_matches("/v1"),
            None,
            "llama3.2",
        );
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

    #[tokio::test]
    async fn chat_stream_with_tools_sends_schemas_and_collects_tool_calls() {
        let server = MockServer::start().await;
        let body = [
            format!(
                "{}\n",
                json!({
                    "message": {
                        "role": "assistant",
                        "content": "Checking",
                        "tool_calls": [{
                            "function": { "name": "get_movie", "arguments": { "id": 7 } }
                        }]
                    },
                    "done": false
                })
            ),
            format!("{}\n", json!({ "done": true })),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;

        let tool = tools::catalog().get("get_movie").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "llama3.2")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(reply.content, "Checking");
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].id, "ollama_0");
        assert_eq!(reply.tool_calls[0].name, "get_movie");
        assert_eq!(reply.tool_calls[0].arguments, json!({ "id": 7 }));
        assert_eq!(deltas.try_recv().ok().as_deref(), Some("Checking"));

        let requests = server.received_requests().await.unwrap();
        let body = requests[0].body_json::<serde_json::Value>().unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "get_movie");
        assert!(body["tools"][0]["function"]["parameters"]["properties"]["id"].is_object());
        assert_eq!(
            body["messages"],
            json!([{ "role": "user", "content": "movies?" }])
        );
    }

    #[tokio::test]
    async fn chat_stream_with_tools_sends_tool_history() {
        let server = MockServer::start().await;
        let body = format!(
            "{}\n{}\n",
            json!({ "message": { "content": "ok" }, "done": false }),
            json!({ "done": true })
        );
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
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
        let (sender, mut deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "llama3.2")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();
        assert_eq!(reply.content, "ok");
        assert!(reply.tool_calls.is_empty());
        assert_eq!(deltas.try_recv().ok().as_deref(), Some("ok"));

        let requests = server.received_requests().await.unwrap();
        let body = requests[0].body_json::<serde_json::Value>().unwrap();
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        let wire = &body["messages"];
        assert_eq!(wire[1]["role"], "assistant");
        assert_eq!(
            wire[1]["tool_calls"][0]["function"]["arguments"],
            json!({ "id": 7 })
        );
        assert_eq!(wire[2]["role"], "tool");
        assert_eq!(wire[2]["tool_name"], "get_movie");
        assert_eq!(wire[2]["content"], "quoted result");
    }

    #[tokio::test]
    async fn chat_stream_with_tools_replays_non_object_arguments_as_an_empty_object() {
        let server = MockServer::start().await;
        let body = format!(
            "{}\n{}\n",
            json!({ "message": { "content": "ok" }, "done": false }),
            json!({ "done": true })
        );
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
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
                    name: "list_movies".into(),
                    arguments: json!("not an object"),
                }],
            },
        ];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        client(&server, None, "llama3.2")
            .chat_stream_with_tools(&messages, &[tool], sender)
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let body = requests[0].body_json::<serde_json::Value>().unwrap();
        assert_eq!(
            body["messages"][1]["tool_calls"][0]["function"]["arguments"],
            json!({})
        );
    }

    #[tokio::test]
    async fn chat_stream_with_tools_reads_reported_token_usage() {
        let server = MockServer::start().await;
        let body = format!(
            "{}\n{}\n",
            json!({ "message": { "content": "ok" }, "done": false }),
            json!({ "done": true, "prompt_eval_count": 12, "eval_count": 5 })
        );
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        let tool = tools::catalog().get("list_movies").unwrap().clone();
        let messages = vec![Message::User("movies?".to_owned())];
        let (sender, _deltas) = tokio::sync::mpsc::channel(64);
        let reply = client(&server, None, "llama3.2")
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
    }
}
