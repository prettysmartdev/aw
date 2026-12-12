//! The OpenAI Chat Completions API, as OpenAI and compatible servers such as
//! Ollama, vLLM and LM Studio serve it: building a streaming request from a
//! [`Request`] and turning the response's server-sent events into
//! [`ModelEvent`]s.
//!
//! [`complete`] does it all:
//!
//! ```
//! use aw::prelude::*;
//! use aw_provider_openai::{self as openai, Options};
//!
//! #[derive(serde::Deserialize)]
//! struct Gpt {
//!     model: String,
//!     api_key: aw::Secret<String>,
//! }
//!
//! #[aw::hook]
//! impl Model for Gpt {
//!     async fn complete(&self, req: Request) -> aw::Result<Events> {
//!         let options = Options::new(&self.model);
//!         openai::complete(openai::BASE_URL, Some(self.api_key.expose()), &req, &options).await
//!     }
//! }
//! ```
//!
//! Compatible servers differ from OpenAI in small ways this module absorbs:
//! tool calls may arrive whole, without an `index`; `finish_reason` may be
//! `stop` although the model called tools; and the token limit is
//! `max_tokens`, where OpenAI wants `max_completion_tokens`.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use aw::http::{self, HttpError};
use aw::provider::{self, Mapper, base64};
use aw::sse::Event;
use aw::{
    Error, Events, Message, ModelEvent, ModelInfo, Part, Pricing, Request, ResultPart, Role, StopReason, ToolCall,
    Usage,
};

/// Where the OpenAI API is.
pub const BASE_URL: &str = "https://api.openai.com/v1";

/// Where a local Ollama serves its OpenAI-compatible API.
pub const OLLAMA_URL: &str = "http://localhost:11434/v1";

/// What a request needs beyond the [`Request`] itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The model, e.g. `gpt-6.2-astra` or `qwen3:8b`.
    pub model: String,
    /// The most tokens to generate, unless the request's `max-tokens`
    /// parameter says otherwise; `None` leaves the server's default.
    pub max_tokens: Option<u32>,
    /// How much the model reasons: `minimal`, `low`, `medium` or `high`;
    /// `None` leaves the model's default.
    pub reasoning_effort: Option<String>,
    /// The provider's name for usage to report in `aw.provider`, such as
    /// `ollama`; `None` names it after the server: `openai` for OpenAI,
    /// `ollama` for a server on Ollama's port, else the server's host.
    pub provider: Option<String>,
}

impl Options {
    /// Options for `model` with the server's defaults.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            max_tokens: None,
            reasoning_effort: None,
            provider: None,
        }
    }
}

/// Starts a streaming completion of `req` at `base_url` (ending in `/v1`)
/// and returns its events as they arrive. `api_key` is sent as a bearer
/// token; local servers need none.
///
/// Fails before streaming when the server refuses the request or cannot be
/// reached; a stream that fails later ends with a [`ModelEvent::Error`].
pub async fn complete(base_url: &str, api_key: Option<&str>, req: &Request, options: &Options) -> aw::Result<Events> {
    let server = Server::of(base_url);
    let body = serde_json::to_vec(&request_body(base_url, req, options))?;
    let mut request = http::Request::post(format!("{}/chat/completions", base_url.trim_end_matches('/')))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream");
    if let Some(key) = api_key {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let response = request
        .body(body)
        .send()
        .await
        .map_err(|error| server.unreachable(error))?;
    let status = response.status();
    if status != 200 {
        let text = response.into_body().text().await.unwrap_or_default();
        return Err(error_for_status(base_url, &options.model, status, &text));
    }
    let name = options.provider.clone().unwrap_or_else(|| server.provider());
    Ok(provider::stream(
        response.into_body().events(),
        StreamMapper::new(server).provider(name),
    ))
}

/// The models the server at `base_url` offers, from `GET /models`, which
/// OpenAI, Ollama and most compatible servers answer. A server that does not
/// list its models answers [`Error::Unsupported`].
pub async fn list_models(base_url: &str, api_key: Option<&str>) -> aw::Result<Vec<ModelInfo>> {
    let server = Server::of(base_url);
    let mut request = http::Request::get(format!("{}/models", base_url.trim_end_matches('/')));
    if let Some(key) = api_key {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let response = request.send().await.map_err(|error| server.unreachable(error))?;
    let status = response.status();
    let text = response.into_body().text().await.unwrap_or_default();
    match status {
        200 => parse_models(base_url, &text),
        404 | 405 | 501 => Err(Error::Unsupported),
        _ => Err(error_for_status(base_url, "", status, &text)),
    }
}

/// The models of a `GET /models` response, newest first when the server
/// says when each was made. From OpenAI itself, only chat models: those
/// for embeddings, images, audio and moderation are left out.
///
/// ```
/// let body = r#"{"object":"list","data":[{"id":"qwen3:8b","object":"model","created":1}]}"#;
/// let models = aw_provider_openai::parse_models(aw_provider_openai::OLLAMA_URL, body).unwrap();
/// assert_eq!(models[0].id, "qwen3:8b");
/// ```
pub fn parse_models(base_url: &str, body: &str) -> aw::Result<Vec<ModelInfo>> {
    let server = Server::of(base_url);
    let name = server.name();
    let value: Value = serde_json::from_str(body)
        .map_err(|error| Error::Backend(format!("{name} answered the model list with invalid JSON: {error}")))?;
    let data = value["data"]
        .as_array()
        .ok_or_else(|| Error::Backend(format!("{name} answered the model list without `data`")))?;
    let mut models: Vec<(i64, ModelInfo)> = data
        .iter()
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            let chat = server != Server::OpenAi || !NOT_CHAT.iter().any(|part| id.contains(part));
            chat.then(|| (model["created"].as_i64().unwrap_or(0), model_info(id, model)))
        })
        .collect();
    models.sort_by_key(|model| std::cmp::Reverse(model.0));
    Ok(models.into_iter().map(|(_, model)| model).collect())
}

/// One listed model, with the context window and prices the servers that
/// list them give: `context_length` or `context_window` in tokens, and
/// `pricing` in US dollars per token as OpenRouter lists it.
fn model_info(id: &str, model: &Value) -> ModelInfo {
    let mut info = ModelInfo::new(id);
    if let Some(tokens) = ["context_length", "context_window"]
        .iter()
        .find_map(|key| model[*key].as_u64())
    {
        info = info.with_context_window(tokens);
    }
    let per_million = |key: &str| {
        let price = &model["pricing"][key];
        price
            .as_f64()
            .or_else(|| price.as_str().and_then(|text| text.parse().ok()))
            .filter(|price: &f64| price.is_finite() && *price >= 0.0)
            .map(|price| price * 1_000_000.0)
    };
    if let (Some(input), Some(output)) = (per_million("prompt"), per_million("completion")) {
        let pricing =
            Pricing::new(input, output).with_cache(per_million("input_cache_read"), per_million("input_cache_write"));
        info = info.with_pricing(&pricing);
    }
    info
}

/// Parts of the ids of OpenAI's models that do not chat.
const NOT_CHAT: [&str; 9] = [
    "embedding",
    "tts",
    "whisper",
    "dall-e",
    "moderation",
    "image",
    "transcribe",
    "audio",
    "realtime",
];

/// The JSON body of a streaming Chat Completions request for `req`.
///
/// System prompts become one system message; each tool result becomes a
/// `tool` message; thinking is dropped, since the API takes none back.
///
/// ```
/// use aw_provider_openai::{Options, request_body};
///
/// let req = aw::Request::new(vec![aw::Message::user("hi")]);
/// let body = request_body(aw_provider_openai::BASE_URL, &req, &Options::new("gpt-x"));
/// assert_eq!(body["model"], "gpt-x");
/// assert_eq!(body["messages"][0]["content"], "hi");
/// assert_eq!(body["stream"], true);
/// ```
pub fn request_body(base_url: &str, req: &Request, options: &Options) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(options.model));
    body.insert("stream".into(), json!(true));
    body.insert("stream_options".into(), json!({"include_usage": true}));
    let max_tokens = req
        .param("max-tokens")
        .and_then(|value| value.parse::<u32>().ok())
        .or(options.max_tokens);
    if let Some(max_tokens) = max_tokens {
        let field = if Server::of(base_url) == Server::OpenAi {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body.insert(field.into(), json!(max_tokens));
    }
    if let Some(temperature) = req.param("temperature").and_then(|value| value.parse::<f64>().ok()) {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(effort) = &options.reasoning_effort {
        body.insert("reasoning_effort".into(), json!(effort));
    }
    let mut messages = Vec::new();
    let system: Vec<&str> = req
        .system
        .iter()
        .map(String::as_str)
        .filter(|text| !text.trim().is_empty())
        .collect();
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system.join("\n\n")}));
    }
    for message in &req.messages {
        push_message(&mut messages, message);
    }
    body.insert("messages".into(), Value::Array(messages));
    if !req.tools.is_empty() {
        let tools = req
            .tools
            .iter()
            .map(|tool| {
                let schema = serde_json::from_str(&tool.input_schema).unwrap_or_else(|_| json!({"type": "object"}));
                json!({"type": "function", "function": {"name": tool.name, "description": tool.description, "parameters": schema}})
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

/// Adds the API's messages for `message`.
fn push_message(messages: &mut Vec<Value>, message: &Message) {
    match message.role {
        Role::User => {
            if let Some(content) = user_content(&message.parts) {
                messages.push(json!({"role": "user", "content": content}));
            }
        }
        Role::Assistant => {
            let text: String = message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let calls: Vec<Value> = message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::ToolCall(call) => Some(json!({
                        "id": call.id,
                        "type": "function",
                        "function": {"name": call.name, "arguments": call.arguments},
                    })),
                    _ => None,
                })
                .collect();
            let mut assistant = Map::new();
            assistant.insert("role".into(), json!("assistant"));
            let text = text.trim();
            assistant.insert(
                "content".into(),
                if text.is_empty() { Value::Null } else { json!(text) },
            );
            if calls.is_empty() && text.is_empty() {
                return;
            }
            if !calls.is_empty() {
                assistant.insert("tool_calls".into(), Value::Array(calls));
            }
            messages.push(Value::Object(assistant));
        }
        Role::Tool => {
            // Tool messages carry text only: a result's images follow in a
            // user message.
            let mut rest = Vec::new();
            for part in &message.parts {
                match part {
                    Part::ToolResult(result) => {
                        messages
                            .push(json!({"role": "tool", "tool_call_id": result.call_id, "content": result.text()}));
                        rest.extend(result.content.iter().filter_map(|part| match part {
                            ResultPart::Blob(blob) => Some(Part::Blob(blob.clone())),
                            _ => None,
                        }));
                    }
                    other => rest.push(other.clone()),
                }
            }
            if let Some(content) = user_content(&rest) {
                messages.push(json!({"role": "user", "content": content}));
            }
        }
        // A role this client does not know has nothing it can send.
        _ => {}
    }
}

/// A user message's content: a string for text alone, else content parts
/// with images inline.
fn user_content(parts: &[Part]) -> Option<Value> {
    let blocks: Vec<Value> = parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) if !text.trim().is_empty() => Some(json!({"type": "text", "text": text})),
            Part::Blob(blob) if blob.mime.starts_with("image/") => Some(json!({
                "type": "image_url",
                "image_url": {"url": format!("data:{};base64,{}", blob.mime, base64(&blob.data))},
            })),
            _ => None,
        })
        .collect();
    match &blocks[..] {
        [] => None,
        [only] if only["type"] == "text" => Some(only["text"].clone()),
        _ => Some(Value::Array(blocks)),
    }
}

/// Which kind of server a base URL names, for its quirks and its errors.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Server {
    OpenAi,
    Ollama,
    Other(String),
}

impl Server {
    fn of(base_url: &str) -> Self {
        let authority = base_url
            .split_once("://")
            .map_or(base_url, |(_, rest)| rest)
            .split('/')
            .next()
            .unwrap_or_default();
        if authority == "api.openai.com" || authority == "api.openai.com:443" {
            Server::OpenAi
        } else if authority.ends_with(":11434") {
            Server::Ollama
        } else {
            Server::Other(authority.to_string())
        }
    }

    /// The provider's name usage reports when the hook's config names none.
    fn provider(&self) -> String {
        match self {
            Server::OpenAi => "openai".to_string(),
            Server::Ollama => "ollama".to_string(),
            Server::Other(authority) => {
                let host = match authority.rsplit_once(':') {
                    Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
                    _ => authority.as_str(),
                };
                host.trim_start_matches('[').trim_end_matches(']').to_string()
            }
        }
    }

    fn name(&self) -> String {
        match self {
            Server::OpenAi => "OpenAI".to_string(),
            Server::Ollama => "Ollama".to_string(),
            Server::Other(authority) => format!("the server at {authority}"),
        }
    }

    /// The error for a request that did not get an answer.
    fn unreachable(&self, error: HttpError) -> Error {
        match (self, &error) {
            (Server::Ollama, HttpError::Unreachable(_)) => {
                Error::Unavailable("could not connect to Ollama; start it with `ollama serve`".to_string())
            }
            (Server::Other(authority), HttpError::Unreachable(_)) => Error::Unavailable(format!(
                "could not connect to {authority}; check that the server is running and the hook's `base_url`"
            )),
            _ => error.into(),
        }
    }
}

/// The error for a response with a status other than 200, with the
/// server's own message when the body has one.
///
/// ```
/// let body = r#"{"error":{"message":"model \"qwen3:8b\" not found, try pulling it first","type":"api_error"}}"#;
/// let error = aw_provider_openai::error_for_status(aw_provider_openai::OLLAMA_URL, "qwen3:8b", 404, body);
/// assert_eq!(error.to_string(), "invalid input: Ollama has no model `qwen3:8b`; download it with `ollama pull qwen3:8b`");
/// ```
pub fn error_for_status(base_url: &str, model: &str, status: u16, body: &str) -> Error {
    let server = Server::of(base_url);
    let name = server.name();
    let (code, message) = api_error(body).unwrap_or_else(|| (String::new(), format!("HTTP {status}")));
    match (status, code.as_str()) {
        (_, "insufficient_quota") => Error::Backend(format!(
            "{name} says the account is out of credit: {message}; check its plan and billing"
        )),
        (401, _) | (_, "invalid_api_key") => {
            let var = if server == Server::OpenAi {
                ", usually OPENAI_API_KEY"
            } else {
                ""
            };
            Error::Backend(format!(
                "{name} rejected the API key: {message}; check the variable the hook's `api_key` comes from{var}"
            ))
        }
        (403, _) => Error::Backend(format!("the API key may not do this: {message}")),
        (404, _) | (_, "model_not_found") => match server {
            Server::Ollama => Error::InvalidInput(format!(
                "Ollama has no model `{model}`; download it with `ollama pull {model}`"
            )),
            _ => Error::InvalidInput(format!(
                "{name} has no model `{model}`: {message}; check the `model` config"
            )),
        },
        (429, _) => Error::Unavailable(format!("rate limited by {name}: {message}")),
        (500..=599, _) => Error::Unavailable(format!("{name} failed with HTTP {status}: {message}")),
        (400 | 413 | 422, _) => Error::InvalidInput(format!("{name} refused the request: {message}")),
        _ => Error::Backend(format!("{name} answered HTTP {status}: {message}")),
    }
}

/// The code (or type) and message of an API error body.
fn api_error(body: &str) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(body).ok()?;
    let error = value.get("error")?;
    if let Some(message) = error.as_str() {
        return Some((String::new(), message.to_string()));
    }
    let text = |key: &str| error.get(key).and_then(Value::as_str).map(str::to_string);
    Some((
        text("code").or_else(|| text("type")).unwrap_or_default(),
        text("message").unwrap_or_default(),
    ))
}

/// Turns the server-sent events of a streaming response into model events.
///
/// Text and reasoning stream as they arrive; tool calls are collected and
/// sent, whole, when the response finishes.
///
/// ```
/// use aw_provider_openai::StreamMapper;
/// use aw::sse::Event;
///
/// let mut mapper = StreamMapper::default();
/// let chunk = Event::new("", r#"{"choices":[{"index":0,"delta":{"content":"Hi"}}]}"#);
/// assert_eq!(mapper.map(&chunk), vec![aw::ModelEvent::TextDelta("Hi".into())]);
/// ```
#[derive(Debug)]
pub struct StreamMapper {
    server: Server,
    provider: String,
    calls: BTreeMap<u64, Call>,
    usage: Usage,
    finish: Option<String>,
    finished: bool,
}

#[derive(Debug, Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

impl Default for StreamMapper {
    fn default() -> Self {
        Self::new(Server::OpenAi)
    }
}

impl StreamMapper {
    fn new(server: Server) -> Self {
        Self {
            provider: server.provider(),
            server,
            calls: BTreeMap::new(),
            usage: Usage::default(),
            finish: None,
            finished: false,
        }
    }

    /// The mapper with usage naming `provider` in `aw.provider`.
    ///
    /// ```
    /// let mapper = aw_provider_openai::StreamMapper::default().provider("vllm");
    /// # drop(mapper);
    /// ```
    pub fn provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = provider.into();
        self
    }

    /// The model events `event` produces, in order.
    pub fn map(&mut self, event: &Event) -> Vec<ModelEvent> {
        if event.data.trim() == "[DONE]" {
            return self.finish();
        }
        match serde_json::from_str::<Value>(&event.data) {
            Ok(chunk) => self.map_chunk(&chunk),
            Err(error) => {
                self.finished = true;
                vec![ModelEvent::Error(Error::Backend(format!(
                    "{} sent an event that is not JSON: {error}",
                    self.server.name()
                )))]
            }
        }
    }

    /// Whether the response is complete: `[DONE]` or an error arrived.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    fn map_chunk(&mut self, chunk: &Value) -> Vec<ModelEvent> {
        if let Some(error) = chunk.get("error") {
            self.finished = true;
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
                .unwrap_or("unknown error");
            return vec![ModelEvent::Error(Error::Unavailable(format!(
                "{} failed: {message}",
                self.server.name()
            )))];
        }
        if let Some(model) = chunk.get("model").and_then(Value::as_str) {
            self.usage.model = Some(model.to_string());
        }
        if let Some(usage) = chunk.get("usage").filter(|usage| usage.is_object()) {
            // `prompt_tokens` counts the cached tokens too; aw's input
            // tokens do not.
            let count = |value: &Value| value.as_u64().unwrap_or_default();
            let cached = usage["prompt_tokens_details"]["cached_tokens"].as_u64();
            self.usage.input_tokens = count(&usage["prompt_tokens"]).saturating_sub(cached.unwrap_or_default());
            self.usage.output_tokens = count(&usage["completion_tokens"]);
            self.usage.cache_read_tokens = cached;
            self.usage.reasoning_tokens = usage["completion_tokens_details"]["reasoning_tokens"].as_u64();
            self.usage.cost_usd = usage["cost"].as_f64().filter(|cost| cost.is_finite() && *cost >= 0.0);
        }
        let mut events = Vec::new();
        for choice in chunk.get("choices").and_then(Value::as_array).into_iter().flatten() {
            let delta = &choice["delta"];
            for key in ["reasoning_content", "reasoning"] {
                if let Some(text) = delta.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()) {
                    events.push(ModelEvent::ThinkingDelta(text.to_string()));
                }
            }
            if let Some(text) = delta
                .get("content")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                events.push(ModelEvent::TextDelta(text.to_string()));
            }
            for call in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
                self.add_call(call);
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish = Some(reason.to_string());
            }
        }
        events
    }

    /// Adds a tool call delta. Calls are keyed by `index`; one without an
    /// index is a new call when it has an id, else more of the last.
    fn add_call(&mut self, delta: &Value) {
        let index = match delta.get("index").and_then(Value::as_u64) {
            Some(index) => index,
            None if delta
                .get("id")
                .is_some_and(|id| id.as_str().is_some_and(|id| !id.is_empty())) =>
            {
                self.calls.keys().next_back().map_or(0, |last| last + 1)
            }
            None => self.calls.keys().next_back().copied().unwrap_or_default(),
        };
        let call = self.calls.entry(index).or_default();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        if let Some(id) = delta.get("id").map(text).filter(|id| !id.is_empty()) {
            call.id = id;
        }
        let function = &delta["function"];
        if let Some(name) = function.get("name").map(text).filter(|name| !name.is_empty()) {
            call.name = name;
        }
        match function.get("arguments") {
            Some(Value::String(part)) => call.arguments.push_str(part),
            Some(object @ Value::Object(_)) => call.arguments = object.to_string(),
            _ => {}
        }
    }

    /// The tool calls, usage and stop reason, once the response is done.
    fn finish(&mut self) -> Vec<ModelEvent> {
        self.finished = true;
        let calls = std::mem::take(&mut self.calls);
        let called = !calls.is_empty();
        let mut events: Vec<ModelEvent> = calls
            .into_values()
            .enumerate()
            .map(|(position, call)| {
                let id = if call.id.is_empty() {
                    format!("call_{position}")
                } else {
                    call.id
                };
                let arguments = if call.arguments.trim().is_empty() {
                    "{}".to_string()
                } else {
                    call.arguments
                };
                ModelEvent::ToolCall(ToolCall::new(id, call.name, arguments))
            })
            .collect();
        let stop = match self.finish.as_deref() {
            _ if called => StopReason::ToolUse,
            Some("stop") | None => StopReason::EndTurn,
            Some("length") => StopReason::MaxTokens,
            Some("tool_calls" | "function_call") => StopReason::ToolUse,
            Some("content_filter") => StopReason::Refusal,
            Some(other) => StopReason::Other(other.to_string()),
        };
        events.push(ModelEvent::Usage(
            self.usage.clone().with_provider(self.provider.clone()),
        ));
        events.push(ModelEvent::Stop(stop));
        events
    }
}

impl Mapper for StreamMapper {
    fn map(&mut self, event: &Event) -> Vec<ModelEvent> {
        StreamMapper::map(self, event)
    }

    fn is_finished(&self) -> bool {
        self.finished
    }

    /// Some servers end the body without `[DONE]`: after a finish reason
    /// that is still a complete response.
    fn cut_off(&mut self) -> Vec<ModelEvent> {
        if self.finish.is_some() {
            return self.finish();
        }
        self.finished = true;
        vec![ModelEvent::Error(Error::Unavailable(format!(
            "the response from {} ended early",
            self.server.name()
        )))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aw::{Blob, Thinking, ToolResult, ToolSpec};

    fn call() -> ToolCall {
        ToolCall::new("call_1", "read_file", r#"{"path":"a.txt"}"#)
    }

    fn chunk(data: &str) -> Event {
        Event::new("", data)
    }

    #[test]
    fn requests_follow_chat_completions() {
        let mut req = Request::new(vec![
            Message::user("read a.txt"),
            Message::new(
                Role::Assistant,
                vec![Part::Thinking(Thinking::new("hmm")), Part::ToolCall(call())],
            ),
            Message::tool_results([ToolResult::ok("call_1", "contents")]),
            Message::new(
                Role::User,
                vec![
                    Part::Text("and this".into()),
                    Part::Blob(Blob::new("image/png", b"hello".to_vec())),
                ],
            ),
        ]);
        req.system = vec!["Be brief.".into(), "Be kind.".into()];
        req.tools = vec![ToolSpec::without_args("read_file", "Reads.")];
        req.params = vec![("max-tokens".into(), "99".into())];
        let body = request_body(BASE_URL, &req, &Options::new("gpt-test"));
        assert_eq!(body["max_completion_tokens"], 99);
        assert_eq!(body["stream_options"]["include_usage"], true);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(
            messages[0],
            json!({"role": "system", "content": "Be brief.\n\nBe kind."})
        );
        assert_eq!(messages[1], json!({"role": "user", "content": "read a.txt"}));
        assert_eq!(messages[2]["content"], Value::Null, "thinking is dropped");
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"a.txt"}"#
        );
        assert_eq!(
            messages[3],
            json!({"role": "tool", "tool_call_id": "call_1", "content": "contents"})
        );
        assert_eq!(
            messages[4]["content"][1]["image_url"]["url"],
            "data:image/png;base64,aGVsbG8="
        );
        assert_eq!(body["tools"][0]["function"]["parameters"]["type"], "object");
        assert!(body.get("reasoning_effort").is_none());

        let local = request_body(OLLAMA_URL, &req, &Options::new("qwen3:8b"));
        assert_eq!(local["max_tokens"], 99);
        assert!(local.get("max_completion_tokens").is_none());
    }

    #[test]
    fn streamed_tool_calls_are_assembled_by_index() {
        let mut mapper = StreamMapper::default();
        let chunks = [
            r#"{"model":"gpt-test-1","choices":[{"index":0,"delta":{"role":"assistant","content":"Reading."}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"reasoning_content":"Let me"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":""}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens_details":{"reasoning_tokens":8}}}"#,
            "[DONE]",
        ];
        let mapped: Vec<ModelEvent> = chunks.iter().flat_map(|data| mapper.map(&chunk(data))).collect();
        assert_eq!(
            mapped,
            vec![
                ModelEvent::TextDelta("Reading.".into()),
                ModelEvent::ThinkingDelta("Let me".into()),
                ModelEvent::ToolCall(call()),
                ModelEvent::Usage(
                    Usage::new(9, 40)
                        .with_cache(Some(3), None)
                        .with_model("gpt-test-1")
                        .with_reasoning_tokens(8)
                        .with_provider("openai")
                ),
                ModelEvent::Stop(StopReason::ToolUse),
            ]
        );
        assert!(mapper.is_finished());
    }

    #[test]
    fn whole_tool_calls_without_an_index_still_stop_for_tools() {
        let mut mapper = StreamMapper::new(Server::Ollama);
        let chunks = [
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"id":"call_a","function":{"name":"read_file","arguments":"{\"path\":\"a.txt\"}"}},{"id":"call_b","function":{"name":"now","arguments":""}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        ];
        let mut mapped: Vec<ModelEvent> = chunks.iter().flat_map(|data| mapper.map(&chunk(data))).collect();
        mapped.extend(mapper.cut_off());
        let names: Vec<_> = mapped
            .iter()
            .filter_map(|event| match event {
                ModelEvent::ToolCall(call) => Some((call.id.as_str(), call.arguments.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(names, [("call_a", r#"{"path":"a.txt"}"#), ("call_b", "{}")]);
        assert_eq!(mapped.last(), Some(&ModelEvent::Stop(StopReason::ToolUse)));
    }

    #[test]
    fn errors_say_what_to_do() {
        let auth = error_for_status(
            BASE_URL,
            "gpt-x",
            401,
            r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#,
        );
        assert!(auth.to_string().contains("Incorrect API key") && auth.to_string().contains("OPENAI_API_KEY"));
        assert!(
            error_for_status(
                BASE_URL,
                "gpt-x",
                429,
                r#"{"error":{"message":"slow down","code":"rate_limit_exceeded"}}"#
            )
            .is_retryable()
        );
        let quota = error_for_status(
            BASE_URL,
            "gpt-x",
            429,
            r#"{"error":{"message":"You exceeded your quota","code":"insufficient_quota"}}"#,
        );
        assert!(!quota.is_retryable());
        assert!(quota.to_string().contains("billing"));
        let missing = error_for_status(
            BASE_URL,
            "gpt-x",
            404,
            r#"{"error":{"message":"The model `gpt-x` does not exist","code":"model_not_found"}}"#,
        );
        assert!(matches!(missing, Error::InvalidInput(message) if message.contains("`model`")));
        assert!(error_for_status("http://gpu:8000/v1", "m", 503, "").is_retryable());

        let refused = Server::Ollama.unreachable(HttpError::Unreachable("the connection was refused".into()));
        assert!(refused.to_string().contains("ollama serve"));
        let other = Server::of("http://gpu:8000/v1").unreachable(HttpError::Unreachable("refused".into()));
        assert!(other.to_string().contains("gpu:8000"));
        assert!(matches!(
            StreamMapper::default()
                .map(&chunk(r#"{"error":{"message":"boom"}}"#))
                .as_slice(),
            [ModelEvent::Error(Error::Unavailable(_))]
        ));
        assert!(matches!(
            StreamMapper::default().cut_off().as_slice(),
            [ModelEvent::Error(Error::Unavailable(_))]
        ));
    }

    #[test]
    fn servers_are_told_apart_by_their_url() {
        assert_eq!(Server::of(BASE_URL), Server::OpenAi);
        assert_eq!(Server::of(OLLAMA_URL), Server::Ollama);
        assert_eq!(Server::of("http://127.0.0.1:11434/v1"), Server::Ollama);
        assert_eq!(Server::of("http://gpu:8000/v1"), Server::Other("gpu:8000".into()));
    }

    #[test]
    fn usage_names_the_provider_from_the_options_or_the_server() {
        let usage = |mapper: StreamMapper| -> Usage {
            let mut mapper = mapper;
            mapper
                .map(&chunk("[DONE]"))
                .into_iter()
                .find_map(|event| match event {
                    ModelEvent::Usage(usage) => Some(usage),
                    _ => None,
                })
                .unwrap()
        };
        let provider = |mapper: StreamMapper| usage(mapper).provider();
        assert_eq!(provider(StreamMapper::default()).as_deref(), Some("openai"));
        assert_eq!(provider(StreamMapper::new(Server::Ollama)).as_deref(), Some("ollama"));
        let other = StreamMapper::new(Server::of("http://gpu.local:8000/v1"));
        assert_eq!(provider(other).as_deref(), Some("gpu.local"));
        let ipv6 = StreamMapper::new(Server::of("http://[::1]:8000/v1"));
        assert_eq!(provider(ipv6).as_deref(), Some("::1"));
        let named = StreamMapper::new(Server::Ollama).provider("openrouter");
        assert_eq!(provider(named).as_deref(), Some("openrouter"));

        let mut mapper = StreamMapper::default();
        mapper.map(&chunk(
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2,"cost":0.0042}}"#,
        ));
        let reported = usage(mapper);
        assert_eq!((reported.input_tokens, reported.cost_usd), (10, Some(0.0042)));
    }

    #[test]
    fn model_lists_carry_context_windows_and_prices_when_given() {
        let body = r#"{"data":[
            {"id":"vendor/big","context_length":200000,"pricing":{"prompt":"0.000003","completion":"0.000015","input_cache_read":"0.0000003"}},
            {"id":"plain"}
        ]}"#;
        let models = parse_models("https://openrouter.ai/api/v1", body).unwrap();
        assert_eq!(models[0].context_window(), Some(200_000));
        let pricing = models[0].pricing().unwrap();
        assert!((pricing.input - 3.0).abs() < 1e-9 && (pricing.output - 15.0).abs() < 1e-9);
        assert!(pricing.cache_read.is_some_and(|price| (price - 0.3).abs() < 1e-9));
        assert_eq!(pricing.cache_write, None);
        assert_eq!((models[1].context_window(), models[1].pricing()), (None, None));
    }

    #[test]
    fn model_lists_keep_chat_models_newest_first() {
        let body = r#"{"object":"list","data":[
            {"id":"gpt-old","created":1},
            {"id":"text-embedding-9","created":5},
            {"id":"gpt-new","created":3}
        ]}"#;
        let ids: Vec<String> = parse_models(BASE_URL, body)
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect();
        assert_eq!(ids, ["gpt-new", "gpt-old"]);
        let local: Vec<String> = parse_models(OLLAMA_URL, r#"{"data":[{"id":"nomic-embedding"}]}"#)
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect();
        assert_eq!(local, ["nomic-embedding"], "only OpenAI's own list is filtered");
        let error = parse_models(OLLAMA_URL, "{}").unwrap_err();
        assert_eq!(error.to_string(), "Ollama answered the model list without `data`");
    }
}
