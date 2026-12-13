//! The Anthropic Messages API: building a streaming request from a
//! [`Request`] and turning the response's server-sent events into
//! [`ModelEvent`]s.
//!
//! [`complete`] does it all, so a model hook is little more than its config:
//!
//! ```
//! use aw::prelude::*;
//! use aw_provider_anthropic::{self as anthropic, Options};
//!
//! #[derive(serde::Deserialize)]
//! struct Claude {
//!     model: String,
//!     api_key: aw::Secret<String>,
//! }
//!
//! #[aw::hook]
//! impl Model for Claude {
//!     async fn complete(&self, req: Request) -> aw::Result<Events> {
//!         let options = Options { model: self.model.clone(), max_tokens: 64000, effort: None };
//!         anthropic::complete(anthropic::BASE_URL, self.api_key.expose(), &req, &options).await
//!     }
//! }
//! ```
//!
//! The pieces are public for hooks that need to change them: [`request_body`]
//! builds the request, [`error_for_status`] reads a failed response and
//! [`StreamMapper`] turns server-sent events into model events.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use aw::http;
use aw::provider::{self, Mapper, base64};
use aw::sse::Event;
use aw::{
    Blob, Error, Events, Message, ModelEvent, ModelInfo, Part, Request, ResultPart, Role, StopReason, ToolCall, Usage,
};

/// The API version this module speaks, sent as `anthropic-version`.
pub const API_VERSION: &str = "2023-06-01";

/// Where the Anthropic API is.
pub const BASE_URL: &str = "https://api.anthropic.com";

/// The provider's name, as usage reports it in `aw.provider`.
pub const PROVIDER: &str = "anthropic";

/// The beta that lets a request say what happens to replayed thinking blocks
/// whose conversation changed, sent as `anthropic-beta` with every request
/// that replays thinking.
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// Starts a streaming completion of `req` at `base_url` and returns its
/// events as they arrive.
///
/// Fails before streaming when the API refuses the request; a stream that
/// fails later ends with a [`ModelEvent::Error`].
pub async fn complete(base_url: &str, api_key: &str, req: &Request, options: &Options) -> aw::Result<Events> {
    let body = request_body(req, options);
    let mut request = http::Request::post(format!("{}/v1/messages", base_url.trim_end_matches('/')))
        .header("x-api-key", api_key)
        .header("anthropic-version", API_VERSION)
        .header("content-type", "application/json")
        .header("accept", "text/event-stream");
    if body.get("thinking").is_some() {
        request = request.header("anthropic-beta", THINKING_BINDING_BETA);
    }
    let response = request.body(serde_json::to_vec(&body)?).send().await?;
    let status = response.status();
    if status != 200 {
        let text = response.into_body().text().await.unwrap_or_default();
        return Err(error_for_status(status, &text));
    }
    Ok(provider::stream(response.into_body().events(), StreamMapper::default()))
}

/// The models the API at `base_url` offers this key, newest first, from
/// `GET /v1/models`.
pub async fn list_models(base_url: &str, api_key: &str) -> aw::Result<Vec<ModelInfo>> {
    let response = http::Request::get(format!("{}/v1/models?limit=1000", base_url.trim_end_matches('/')))
        .header("x-api-key", api_key)
        .header("anthropic-version", API_VERSION)
        .send()
        .await?;
    let status = response.status();
    let text = response.into_body().text().await.unwrap_or_default();
    if status != 200 {
        return Err(error_for_status(status, &text));
    }
    parse_models(&text)
}

/// The models of a `GET /v1/models` response: each `id`, its
/// `display_name` as the label and its `max_input_tokens`, when given, as
/// `aw.context-window`.
///
/// ```
/// let body = r#"{"data":[{"type":"model","id":"claude-x-1","display_name":"Claude X 1"}],"has_more":false}"#;
/// let models = aw_provider_anthropic::parse_models(body).unwrap();
/// assert_eq!(models[0].id, "claude-x-1");
/// assert_eq!(models[0].label.as_deref(), Some("Claude X 1"));
/// ```
pub fn parse_models(body: &str) -> aw::Result<Vec<ModelInfo>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| Error::Backend(format!("Anthropic answered the model list with invalid JSON: {error}")))?;
    let data = value["data"]
        .as_array()
        .ok_or_else(|| Error::Backend("Anthropic answered the model list without `data`".to_string()))?;
    Ok(data
        .iter()
        .filter_map(|model| {
            let mut info = ModelInfo::new(model["id"].as_str()?);
            if let Some(label) = model["display_name"].as_str() {
                info = info.with_label(label);
            }
            if let Some(tokens) = model["max_input_tokens"].as_u64() {
                info = info.with_context_window(tokens);
            }
            Some(info)
        })
        .collect())
}

/// What a request needs beyond the [`Request`] itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The model, e.g. `claude-opus-5-5`.
    pub model: String,
    /// The most tokens to generate, unless the request's `max-tokens`
    /// parameter says otherwise.
    pub max_tokens: u32,
    /// How much effort the model spends, thinking included: `low`, `medium`,
    /// `high`, `xhigh` or `max`; `None` leaves the model's default.
    pub effort: Option<String>,
}

/// The JSON body of a streaming Messages API request for `req`.
///
/// System prompts become system blocks; tool messages become user messages
/// with `tool_result` blocks; consecutive messages of one role are merged,
/// and empty text is dropped, as the API requires. The system prompt and the
/// last message are marked for prompt caching.
///
/// A request that replays thinking asks the API to drop the thinking blocks
/// whose conversation has changed since they were made, instead of refusing
/// the request: a manifest reload that changes the tools, or a compaction
/// that keeps the last turns, changes it. That needs
/// [`THINKING_BINDING_BETA`], which [`complete`] sends.
///
/// ```
/// use aw_provider_anthropic::{Options, request_body};
///
/// let options = Options { model: "claude-x".into(), max_tokens: 1024, effort: None };
/// let body = request_body(&aw::Request::new(vec![aw::Message::user("hi")]), &options);
/// assert_eq!(body["model"], "claude-x");
/// assert_eq!(body["messages"][0]["content"][0]["text"], "hi");
/// assert_eq!(body["stream"], true);
/// ```
pub fn request_body(req: &Request, options: &Options) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(options.model));
    let max_tokens = req
        .param("max-tokens")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(options.max_tokens);
    body.insert("max_tokens".into(), json!(max_tokens));
    body.insert("stream".into(), json!(true));
    if let Some(temperature) = req.param("temperature").and_then(|value| value.parse::<f64>().ok()) {
        body.insert("temperature".into(), json!(temperature));
    }
    let system: Vec<&String> = req.system.iter().filter(|text| !text.trim().is_empty()).collect();
    if !system.is_empty() {
        let mut blocks: Vec<Value> = system
            .iter()
            .map(|text| json!({"type": "text", "text": text}))
            .collect();
        mark_for_cache(blocks.last_mut());
        body.insert("system".into(), Value::Array(blocks));
    }
    let mut messages = messages(&req.messages);
    if let Some(Value::Array(content)) = messages.last_mut().and_then(|message| message.get_mut("content")) {
        mark_for_cache(content.last_mut());
    }
    body.insert("messages".into(), Value::Array(messages));
    if !req.tools.is_empty() {
        let tools = req
            .tools
            .iter()
            .map(|tool| {
                let schema = serde_json::from_str(&tool.input_schema).unwrap_or_else(|_| json!({"type": "object"}));
                json!({"name": tool.name, "description": tool.description, "input_schema": schema})
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(effort) = &options.effort {
        body.insert("output_config".into(), json!({"effort": effort}));
    }
    if replays_thinking(&req.messages) {
        body.insert(
            "thinking".into(),
            json!({"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}),
        );
    }
    Value::Object(body)
}

/// Whether `messages` send thinking back to the API: signed or redacted
/// thinking in an assistant message. Only a thinking model made them, so a
/// request without them leaves `thinking` to the model's default.
fn replays_thinking(messages: &[Message]) -> bool {
    messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| &message.parts)
        .any(|part| match part {
            Part::Thinking(thinking) => thinking.signature.is_some(),
            Part::RedactedThinking(_) => true,
            _ => false,
        })
}

fn mark_for_cache(block: Option<&mut Value>) {
    if let Some(Value::Object(block)) = block {
        block.insert("cache_control".into(), json!({"type": "ephemeral"}));
    }
}

/// The API's messages: user and assistant only, alternating.
fn messages(messages: &[Message]) -> Vec<Value> {
    let mut merged: Vec<(&str, Vec<Value>)> = Vec::new();
    for message in messages {
        let role = match message.role {
            Role::User | Role::Tool => "user",
            Role::Assistant => "assistant",
            _ => continue,
        };
        let blocks: Vec<Value> = message.parts.iter().filter_map(block).collect();
        if blocks.is_empty() {
            continue;
        }
        match merged.last_mut() {
            Some((last, content)) if *last == role => content.extend(blocks),
            _ => merged.push((role, blocks)),
        }
    }
    merged
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect()
}

fn block(part: &Part) -> Option<Value> {
    match part {
        Part::Text(text) if text.trim().is_empty() => None,
        Part::Text(text) => Some(json!({"type": "text", "text": text})),
        Part::ToolCall(call) => {
            let input: Value = serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
            Some(json!({"type": "tool_use", "id": call.id, "name": call.name, "input": input}))
        }
        Part::ToolResult(result) => Some(json!({
            "type": "tool_result",
            "tool_use_id": result.call_id,
            "content": result.content.iter().filter_map(result_block).collect::<Vec<_>>(),
            "is_error": result.is_error,
        })),
        Part::Blob(blob) => image(blob),
        Part::Thinking(thinking) => thinking
            .signature
            .as_ref()
            .map(|signature| json!({"type": "thinking", "thinking": thinking.text, "signature": signature})),
        Part::RedactedThinking(data) => Some(json!({"type": "redacted_thinking", "data": data})),
        _ => None,
    }
}

/// A block of a `tool_result`'s content: text and images only.
fn result_block(part: &ResultPart) -> Option<Value> {
    match part {
        ResultPart::Text(text) if text.is_empty() => None,
        ResultPart::Text(text) => Some(json!({"type": "text", "text": text})),
        ResultPart::Blob(blob) => image(blob),
        _ => None,
    }
}

fn image(blob: &Blob) -> Option<Value> {
    blob.mime.starts_with("image/").then(|| {
        json!({
            "type": "image",
            "source": {"type": "base64", "media_type": blob.mime, "data": base64(&blob.data)},
        })
    })
}

/// The error for a response with a status other than 200, with the API's own
/// message when the body has one.
///
/// ```
/// let body = r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
/// let error = aw_provider_anthropic::error_for_status(529, body);
/// assert!(error.is_retryable());
/// assert_eq!(error.to_string(), "Anthropic is overloaded: Overloaded");
/// ```
pub fn error_for_status(status: u16, body: &str) -> Error {
    let (kind, message) = api_error(body).unwrap_or_else(|| (String::new(), format!("HTTP {status}")));
    match (status, kind.as_str()) {
        (401, _) | (_, "authentication_error") => Error::Backend(format!(
            "Anthropic rejected the API key: {message}; check the variable the hook's `api_key` comes from, usually ANTHROPIC_API_KEY"
        )),
        (403, _) | (_, "permission_error") => Error::Backend(format!("the API key may not do this: {message}")),
        (404, _) | (_, "not_found_error") => {
            Error::InvalidInput(format!("not found: {message}; check the `model` config"))
        }
        (429, _) | (_, "rate_limit_error") => Error::Unavailable(format!("rate limited by Anthropic: {message}")),
        (529, _) | (_, "overloaded_error") => Error::Unavailable(format!("Anthropic is overloaded: {message}")),
        (500..=599, _) => Error::Unavailable(format!("Anthropic failed with HTTP {status}: {message}")),
        (400 | 413, _) => Error::InvalidInput(format!("Anthropic refused the request: {message}")),
        _ => Error::Backend(format!("Anthropic answered HTTP {status}: {message}")),
    }
}

/// The type and message of an API error body.
fn api_error(body: &str) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(body).ok()?;
    let error = value.get("error")?;
    let text = |key: &str| error.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    Some((text("type"), text("message")))
}

/// Turns the server-sent events of a streaming response into model events.
///
/// ```
/// use aw_provider_anthropic::StreamMapper;
/// use aw::sse::Event;
///
/// let mut mapper = StreamMapper::default();
/// let delta = Event::new(
///     "content_block_delta",
///     r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#,
/// );
/// assert_eq!(mapper.map(&delta), vec![aw::ModelEvent::TextDelta("Hi".into())]);
/// ```
#[derive(Debug, Default)]
pub struct StreamMapper {
    blocks: BTreeMap<u64, Block>,
    usage: Usage,
    stop: Option<StopReason>,
    finished: bool,
}

#[derive(Debug)]
enum Block {
    Text,
    Thinking { signature: String },
    ToolUse { id: String, name: String, json: String },
    Other,
}

impl StreamMapper {
    /// The model events `event` produces, in order.
    pub fn map(&mut self, event: &Event) -> Vec<ModelEvent> {
        if event.event == "ping" {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(&event.data) {
            Ok(data) => self.map_data(&event.event, &data),
            Err(error) => {
                self.finished = true;
                vec![ModelEvent::Error(Error::Backend(format!(
                    "Anthropic sent an event that is not JSON: {error}"
                )))]
            }
        }
    }

    /// Whether the response is complete: `message_stop` or an error arrived.
    /// A body that ends before then was cut off.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    fn map_data(&mut self, event: &str, data: &Value) -> Vec<ModelEvent> {
        let index = data.get("index").and_then(Value::as_u64).unwrap_or_default();
        let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        match event {
            "message_start" => {
                let message = &data["message"];
                self.usage.model = message.get("model").and_then(Value::as_str).map(str::to_string);
                self.read_usage(&message["usage"]);
                Vec::new()
            }
            "content_block_start" => {
                let block = &data["content_block"];
                let (kept, events) = match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let initial = text(block, "text");
                        let events = if initial.is_empty() {
                            Vec::new()
                        } else {
                            vec![ModelEvent::TextDelta(initial)]
                        };
                        (Block::Text, events)
                    }
                    Some("redacted_thinking") => {
                        (Block::Other, vec![ModelEvent::RedactedThinking(text(block, "data"))])
                    }
                    Some("thinking") => (
                        Block::Thinking {
                            signature: text(block, "signature"),
                        },
                        Vec::new(),
                    ),
                    Some("tool_use") => (
                        Block::ToolUse {
                            id: text(block, "id"),
                            name: text(block, "name"),
                            json: String::new(),
                        },
                        Vec::new(),
                    ),
                    _ => (Block::Other, Vec::new()),
                };
                self.blocks.insert(index, kept);
                events
            }
            "content_block_delta" => self.delta(index, &data["delta"]),
            "content_block_stop" => match self.blocks.remove(&index) {
                Some(Block::ToolUse { id, name, json }) => {
                    let arguments = if json.trim().is_empty() { "{}".to_string() } else { json };
                    vec![ModelEvent::ToolCall(ToolCall::new(id, name, arguments))]
                }
                Some(Block::Thinking { signature }) if !signature.is_empty() => {
                    vec![ModelEvent::ThinkingSignature(signature)]
                }
                _ => Vec::new(),
            },
            "message_delta" => {
                self.stop = data["delta"]
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .map(stop_reason);
                self.read_usage(&data["usage"]);
                Vec::new()
            }
            "message_stop" => {
                self.finished = true;
                vec![
                    ModelEvent::Usage(self.usage.clone().with_provider(PROVIDER)),
                    ModelEvent::Stop(self.stop.take().unwrap_or(StopReason::EndTurn)),
                ]
            }
            "error" => {
                self.finished = true;
                let kind = text(&data["error"], "type");
                let message = text(&data["error"], "message");
                vec![ModelEvent::Error(stream_error(&kind, &message))]
            }
            _ => Vec::new(),
        }
    }

    fn delta(&mut self, index: u64, delta: &Value) -> Vec<ModelEvent> {
        let field = |key: &str| delta.get(key).and_then(Value::as_str).unwrap_or_default();
        match (delta.get("type").and_then(Value::as_str), self.blocks.get_mut(&index)) {
            (Some("text_delta"), _) => vec![ModelEvent::TextDelta(field("text").to_string())],
            (Some("thinking_delta"), _) => vec![ModelEvent::ThinkingDelta(field("thinking").to_string())],
            (Some("signature_delta"), Some(Block::Thinking { signature })) => {
                signature.push_str(field("signature"));
                Vec::new()
            }
            (Some("input_json_delta"), Some(Block::ToolUse { json, .. })) => {
                json.push_str(field("partial_json"));
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn read_usage(&mut self, usage: &Value) {
        let count = |key: &str| usage.get(key).and_then(Value::as_u64);
        if let Some(input) = count("input_tokens") {
            self.usage.input_tokens = input;
        }
        if let Some(output) = count("output_tokens") {
            self.usage.output_tokens = output;
        }
        if let Some(read) = count("cache_read_input_tokens") {
            self.usage.cache_read_tokens = Some(read);
        }
        if let Some(written) = count("cache_creation_input_tokens") {
            self.usage.cache_write_tokens = Some(written);
        }
    }
}

impl Mapper for StreamMapper {
    fn map(&mut self, event: &Event) -> Vec<ModelEvent> {
        StreamMapper::map(self, event)
    }

    fn is_finished(&self) -> bool {
        self.finished
    }

    fn cut_off(&mut self) -> Vec<ModelEvent> {
        vec![ModelEvent::Error(Error::Unavailable(
            "the response from Anthropic ended early".to_string(),
        ))]
    }
}

fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "refusal" => StopReason::Refusal,
        other => StopReason::Other(other.to_string()),
    }
}

/// The error for an `error` event in the middle of a stream.
fn stream_error(kind: &str, message: &str) -> Error {
    match kind {
        "overloaded_error" => Error::Unavailable(format!("Anthropic is overloaded: {message}")),
        "rate_limit_error" => Error::Unavailable(format!("rate limited by Anthropic: {message}")),
        "api_error" => Error::Unavailable(format!("Anthropic failed: {message}")),
        "invalid_request_error" => Error::InvalidInput(format!("Anthropic refused the request: {message}")),
        _ => Error::Backend(format!("Anthropic failed ({kind}): {message}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aw::{Thinking, ToolResult, ToolSpec};

    fn options() -> Options {
        Options {
            model: "claude-test".into(),
            max_tokens: 1024,
            effort: None,
        }
    }

    fn call() -> ToolCall {
        ToolCall::new("toolu_1", "read_file", r#"{"path":"a.txt"}"#)
    }

    #[test]
    fn requests_follow_the_messages_api() {
        let mut req = Request::new(vec![
            Message::user("read a.txt"),
            Message::new(
                Role::Assistant,
                vec![
                    Part::Thinking(Thinking::new("hmm").with_signature("sig")),
                    Part::Text(" ".into()),
                    Part::ToolCall(call()),
                ],
            ),
            Message::tool_results([ToolResult::ok("toolu_1", "contents")]),
            Message::user("thanks"),
        ]);
        req.system = vec!["Be brief.".into()];
        req.tools = vec![ToolSpec::without_args("read_file", "Reads.")];
        req.params = vec![("max-tokens".into(), "99".into())];
        let body = request_body(&req, &options());
        assert_eq!(body["max_tokens"], 99);
        assert_eq!(body["system"][0]["text"], "Be brief.");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "tool results and the next user message merge");
        assert_eq!(messages[1]["content"][0]["type"], "thinking");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use", "blank text is dropped");
        assert_eq!(messages[1]["content"][1]["input"]["path"], "a.txt");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(messages[2]["content"][1]["text"], "thanks");
        assert_eq!(messages[2]["content"][1]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert!(body.get("output_config").is_none());
        assert_eq!(
            body["thinking"],
            json!({"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}),
            "replayed thinking is dropped, not refused, when the conversation changed"
        );
    }

    #[test]
    fn requests_without_replayed_thinking_leave_thinking_alone() {
        let unsigned = Message::new(Role::Assistant, vec![Part::Thinking(Thinking::new("hmm"))]);
        let req = Request::new(vec![Message::user("hi"), unsigned, Message::user("again")]);
        assert!(request_body(&req, &options()).get("thinking").is_none());
        let redacted = Message::new(Role::Assistant, vec![Part::RedactedThinking("opaque".into())]);
        let req = Request::new(vec![Message::user("hi"), redacted, Message::user("again")]);
        assert_eq!(
            request_body(&req, &options())["thinking"]["block_binding"]["prefix_mismatch_behavior"],
            "drop_block"
        );
    }

    #[test]
    fn thinking_and_images() {
        let req = Request::new(vec![Message::new(
            Role::User,
            vec![Part::Blob(Blob::new("image/png", b"hello".to_vec()))],
        )]);
        let body = request_body(
            &req,
            &Options {
                effort: Some("high".into()),
                ..options()
            },
        );
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["messages"][0]["content"][0]["source"]["data"], "aGVsbG8=");
    }

    fn event(event: &str, data: &str) -> Event {
        Event::new(event, data)
    }

    #[test]
    fn streams_map_to_model_events() {
        let mut mapper = StreamMapper::default();
        let events = [
            event(
                "message_start",
                r#"{"message":{"model":"claude-test-1","usage":{"input_tokens":12,"cache_read_input_tokens":3,"cache_creation_input_tokens":4,"output_tokens":1}}}"#,
            ),
            event(
                "content_block_start",
                r#"{"index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            ),
            event(
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"Let me"}}"#,
            ),
            event(
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"signature_delta","signature":"abc"}}"#,
            ),
            event("content_block_stop", r#"{"index":0}"#),
            event(
                "content_block_start",
                r#"{"index":1,"content_block":{"type":"text","text":""}}"#,
            ),
            event("ping", "{}"),
            event(
                "content_block_delta",
                r#"{"index":1,"delta":{"type":"text_delta","text":"Reading."}}"#,
            ),
            event("content_block_stop", r#"{"index":1}"#),
            event(
                "content_block_start",
                r#"{"index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}"#,
            ),
            event(
                "content_block_delta",
                r#"{"index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
            ),
            event(
                "content_block_delta",
                r#"{"index":2,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}"#,
            ),
            event("content_block_stop", r#"{"index":2}"#),
            event(
                "message_delta",
                r#"{"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":40}}"#,
            ),
            event("message_stop", "{}"),
        ];
        let mapped: Vec<ModelEvent> = events.iter().flat_map(|event| mapper.map(event)).collect();
        assert_eq!(
            mapped,
            vec![
                ModelEvent::ThinkingDelta("Let me".into()),
                ModelEvent::ThinkingSignature("abc".into()),
                ModelEvent::TextDelta("Reading.".into()),
                ModelEvent::ToolCall(call()),
                ModelEvent::Usage(
                    Usage::new(12, 40)
                        .with_cache(Some(3), Some(4))
                        .with_model("claude-test-1")
                        .with_provider("anthropic")
                ),
                ModelEvent::Stop(StopReason::ToolUse),
            ]
        );
        assert!(mapper.is_finished());
    }

    #[test]
    fn redacted_thinking_and_refusals_are_kept() {
        let mut mapper = StreamMapper::default();
        let mut mapped = mapper.map(&event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"redacted_thinking","data":"opaque"}}"#,
        ));
        mapped.extend(mapper.map(&event("content_block_stop", r#"{"index":0}"#)));
        mapped.extend(mapper.map(&event("message_delta", r#"{"delta":{"stop_reason":"refusal"}}"#)));
        mapped.extend(mapper.map(&event("message_stop", "{}")));
        assert_eq!(mapped[0], ModelEvent::RedactedThinking("opaque".into()));
        assert_eq!(mapped.last(), Some(&ModelEvent::Stop(StopReason::Refusal)));
        let message = Message::new(Role::Assistant, vec![Part::RedactedThinking("opaque".into())]);
        assert_eq!(
            messages(&[message])[0]["content"][0],
            json!({"type": "redacted_thinking", "data": "opaque"})
        );
        assert_eq!(stop_reason("pause_turn"), StopReason::Other("pause_turn".into()));
    }

    #[test]
    fn tool_results_keep_their_images() {
        let result = ToolResult::new(
            "toolu_1",
            vec![
                ResultPart::Text("a chart".into()),
                ResultPart::Blob(Blob::new("image/png", vec![1, 2])),
            ],
        );
        let content = &messages(&[Message::tool_results([result])])[0]["content"][0]["content"];
        assert_eq!(content[0]["text"], "a chart");
        assert_eq!(content[1]["type"], "image");
    }

    #[test]
    fn tool_calls_without_input_get_an_empty_object() {
        let mut mapper = StreamMapper::default();
        mapper.map(&event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"tool_use","id":"t","name":"now"}}"#,
        ));
        let mapped = mapper.map(&event("content_block_stop", r#"{"index":0}"#));
        assert!(matches!(&mapped[..], [ModelEvent::ToolCall(call)] if call.arguments == "{}"));
    }

    #[test]
    fn errors_say_what_to_do() {
        let mut mapper = StreamMapper::default();
        let mapped = mapper.map(&event(
            "error",
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        ));
        assert_eq!(
            mapped,
            vec![ModelEvent::Error(Error::Unavailable(
                "Anthropic is overloaded: Overloaded".into()
            ))]
        );
        assert!(mapper.is_finished());

        let auth = error_for_status(
            401,
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
        );
        assert!(auth.to_string().contains("invalid x-api-key") && auth.to_string().contains("ANTHROPIC_API_KEY"));
        assert!(error_for_status(429, "").is_retryable());
        assert!(error_for_status(503, "<html>").is_retryable());
        assert!(matches!(error_for_status(400, ""), Error::InvalidInput(_)));
        assert!(matches!(error_for_status(404, ""), Error::InvalidInput(message) if message.contains("model")));
        assert!(matches!(
            StreamMapper::default().map(&event("x", "nope")).as_slice(),
            [ModelEvent::Error(Error::Backend(_))]
        ));
    }

    #[test]
    fn model_lists_carry_labels_and_context_windows() {
        let body =
            r#"{"data":[{"id":"claude-a","display_name":"Claude A","max_input_tokens":200000},{"id":"claude-b"}]}"#;
        let models = parse_models(body).unwrap();
        assert_eq!(
            models[0].ext,
            vec![("aw.context-window".to_string(), "200000".to_string())]
        );
        assert_eq!(models[1].label, None);
        assert!(parse_models("nope").unwrap_err().to_string().contains("invalid JSON"));
    }
}
