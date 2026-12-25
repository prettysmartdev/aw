//! The values hooks exchange, as `aw:hooks/types` defines them.
//!
//! These are the SDK's own types, not the generated bindings: each record
//! and each enum is `#[non_exhaustive]`, records are built with constructors
//! and `with_*` methods, so hook code keeps compiling when a later contract
//! adds a field or a case. They convert to and from the
//! bindings at the boundary (see `convert`).
//!
//! ```
//! use aw::{Message, Request, ToolSpec};
//!
//! let req = Request::new(vec![Message::user("hello")])
//!     .with_system("Answer briefly.")
//!     .with_tool(ToolSpec::without_args("time", "The current time."))
//!     .with_param("max-tokens", "512");
//! assert_eq!(req.param("max-tokens"), Some("512"));
//! ```

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Error, Progress, Result};

/// Extensions: namespaced keys, such as `anthropic.cache` or
/// `mcp.annotations`, each with a JSON value. Data a record has no field for
/// goes here.
pub type Ext = Vec<(String, String)>;

/// The JSON value of extension `key` in `ext`, if any.
pub fn ext_get<'a>(ext: &'a Ext, key: &str) -> Option<&'a str> {
    ext.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

/// Data of a kind the types have no case for, named by a namespaced `type`,
/// such as `openai.audio`, with a JSON `data`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Custom {
    /// The namespaced type.
    pub r#type: String,
    /// The data, as JSON.
    pub data: String,
}

impl Custom {
    /// Data of type `type` as the JSON `data`.
    pub fn new(r#type: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            r#type: r#type.into(),
            data: data.into(),
        }
    }
}

/// Who a message is from. The system prompt is [`Request::system`].
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// The person using the agent.
    User,
    /// The model.
    Assistant,
    /// Tool results.
    Tool,
}

/// A tool offered to the model.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// The tool's name.
    pub name: String,
    /// What the model reads about it.
    pub description: String,
    /// JSON Schema of the tool's arguments.
    pub input_schema: String,
    /// Extensions, such as `mcp.annotations`. `aw.effect` holds the tool's
    /// effect; see [`ToolSpec::effect`].
    pub ext: Ext,
}

/// Whether a call to a tool can be repeated: the value of `aw.effect` in
/// [`ToolSpec::ext`], as `"pure"`, `"idempotent"` or `"once"`.
///
/// It tells a hook that has to decide about a call whose outcome is unknown,
/// such as one that was running when aw was killed, whether running it again
/// is safe. It is information the tool's author gives, never a grant: it
/// changes no permission, and every call still goes through the gates.
///
/// In an `#[aw::tools]` block, `#[effect(pure)]`, `#[effect(idempotent)]` or
/// `#[effect(once)]` on a method declares it. A spec built by hand takes it
/// with [`ToolSpec::with_effect`].
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// The call only reads: it changes nothing, so it can run any number of
    /// times.
    Pure,
    /// The call changes something, and repeating it with the same arguments
    /// changes nothing more, such as writing a whole file.
    Idempotent,
    /// Repeating the call may do its work twice, such as sending a message.
    /// This is what a tool that declares nothing counts as.
    #[default]
    Once,
}

impl Effect {
    fn name(self) -> &'static str {
        match self {
            Self::Pure => "pure",
            Self::Idempotent => "idempotent",
            Self::Once => "once",
        }
    }
}

/// A model a model hook offers, as `models` lists it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// The id the hook's model config takes.
    pub id: String,
    /// A name for people, when the provider gives one.
    pub label: Option<String>,
    /// Extensions. `aw.context-window` (tokens; see
    /// [`ModelInfo::context_window`]) and `aw.pricing` (see
    /// [`ModelInfo::pricing`]) hold what the backend knows of the model.
    pub ext: Ext,
}

/// What a model costs, in US dollars per million tokens: the value of
/// `aw.pricing` in [`ModelInfo::ext`], as
/// `{"input": …, "output": …, "cache-read": …, "cache-write": …}`.
///
/// ```
/// let pricing = aw::Pricing::new(3.0, 15.0).with_cache(Some(0.3), Some(3.75));
/// let model = aw::ModelInfo::new("m").with_pricing(&pricing);
/// assert_eq!(model.pricing(), Some(pricing));
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Pricing {
    /// Input tokens that were neither read from nor written to the cache.
    pub input: f64,
    /// Output tokens, reasoning included.
    pub output: f64,
    /// Input tokens read from the cache, when the price differs from
    /// `input`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    /// Input tokens written to the cache, when the price differs from
    /// `input`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

/// A tool call requested by the model.
#[non_exhaustive]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    /// The call's id, which its result names.
    pub id: String,
    /// The tool called.
    pub name: String,
    /// The arguments, as a JSON object.
    pub arguments: String,
    #[serde(skip)]
    pub(crate) progress: Progress,
}

// The local progress handle is not part of a call's identity.
impl Eq for ToolCall {}

impl PartialEq for ToolCall {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.name == other.name && self.arguments == other.arguments
    }
}

/// Binary content such as an image.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    /// Its media type, such as `image/png`.
    pub mime: String,
    /// The bytes.
    pub data: Vec<u8>,
}

/// One piece of a tool result.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResultPart {
    /// Text.
    Text(String),
    /// Binary content such as an image.
    Blob(Blob),
    /// Content of another kind.
    Custom(Custom),
}

/// The outcome of a tool call.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    /// The call this answers.
    pub call_id: String,
    /// What the model is told: text, images and other content.
    pub content: Vec<ResultPart>,
    /// Whether the call failed; the model sees the content either way.
    pub is_error: bool,
    /// How the call ended, in a few words for the user, such as `exit 101`.
    /// Output hooks show it beside the call; models never see it.
    pub status: Option<String>,
    /// Extensions.
    pub ext: Ext,
}

/// The model's reasoning before it answered.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thinking {
    /// The reasoning.
    pub text: String,
    /// The provider's signature over the text, which some providers need to
    /// see again in later requests.
    pub signature: Option<String>,
}

/// One piece of a message.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Part {
    /// Text.
    Text(String),
    /// A tool call the model asked for.
    ToolCall(ToolCall),
    /// The result of a tool call.
    ToolResult(ToolResult),
    /// Binary content such as an image.
    Blob(Blob),
    /// The model's reasoning.
    Thinking(Thinking),
    /// Reasoning the provider encrypted, as it sent it, to send back in
    /// later requests.
    RedactedThinking(String),
    /// Content of another kind.
    Custom(Custom),
}

/// One message of the conversation.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Who it is from.
    pub role: Role,
    /// Its content, in order.
    pub parts: Vec<Part>,
}

/// Everything a model needs for one completion.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The system prompt, one block each.
    pub system: Vec<String>,
    /// The conversation.
    pub messages: Vec<Message>,
    /// The tools on offer.
    pub tools: Vec<ToolSpec>,
    /// Model parameters such as `max-tokens`, as name and value.
    pub params: Vec<(String, String)>,
    /// What the request is for, such as `aw.purpose` or `aw.thread`, for
    /// hooks that route, cache or account for requests.
    pub meta: Ext,
}

/// Token and cost accounting for one completion.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens read, not counting those read from or written to the
    /// provider's cache, which `cache_read_tokens` and `cache_write_tokens`
    /// count.
    pub input_tokens: u64,
    /// Tokens written, reasoning included.
    pub output_tokens: u64,
    /// Input tokens read from the provider's cache.
    pub cache_read_tokens: Option<u64>,
    /// Input tokens written to the provider's cache.
    pub cache_write_tokens: Option<u64>,
    /// The model that served the request.
    pub model: Option<String>,
    /// The cost in US dollars, when the provider reports it.
    pub cost_usd: Option<f64>,
    /// Output tokens spent reasoning, when the provider reports them apart.
    pub reasoning_tokens: Option<u64>,
    /// Extensions. `aw.provider` names the provider that served the
    /// request; see [`Usage::provider`].
    pub ext: Ext,
}

/// Why the model stopped.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    /// It finished its answer.
    EndTurn,
    /// It called tools and waits for their results.
    ToolUse,
    /// It reached the request's token limit.
    MaxTokens,
    /// It declined to answer.
    Refusal,
    /// Another reason, as the provider named it.
    Other(String),
}

/// One event in a streamed completion.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ModelEvent {
    /// More of the answer's text.
    TextDelta(String),
    /// More of the model's reasoning.
    ThinkingDelta(String),
    /// A tool call, whole.
    ToolCall(ToolCall),
    /// Accounting for the completion.
    Usage(Usage),
    /// Why the model stopped.
    Stop(StopReason),
    /// The signature that closes the thinking streamed so far.
    ThinkingSignature(String),
    /// A block of encrypted reasoning, whole.
    RedactedThinking(String),
    /// An event of another kind.
    Custom(Custom),
    /// The completion failed; no events follow.
    Error(Error),
}

/// A tool call to check, with what a gate needs to judge it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRequest {
    /// The call.
    pub call: ToolCall,
    /// The spec of the tool called, when it was offered.
    pub spec: Option<ToolSpec>,
    /// The hook that made the call, when it is not the driver: set by the
    /// host, which builds every check request.
    pub origin: Option<String>,
    /// Extensions.
    pub ext: Ext,
}

/// A gate's verdict on a tool call.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    /// Run the call, possibly rewritten.
    Allow(ToolCall),
    /// Refuse the call, with the reason shown to the model.
    Deny(String),
}

/// One answer the user can pick.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    /// What the hook gets back, and the key the user presses.
    pub key: String,
    /// What the user reads.
    pub label: String,
}

/// A question for the user.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// The question.
    pub text: String,
    /// The answers.
    pub choices: Vec<Choice>,
    /// The key taken when the user just presses Enter.
    pub default_key: Option<String>,
    /// Who asks, such as the hook or thread, for the prompt to show.
    pub source: Option<String>,
    /// Extensions.
    pub ext: Ext,
}

/// A tool call that ran, and how long it took.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRun {
    /// The call.
    pub call: ToolCall,
    /// Its result.
    pub result: ToolResult,
    /// How long it ran.
    pub duration_ms: u64,
}

/// A tool call that was refused before it ran.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRefusal {
    /// The call.
    pub call: ToolCall,
    /// Why, as told to the model.
    pub reason: String,
}

/// Which pipe produced a chunk of tool output.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// Output produced while a tool runs.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// The originating pipe.
    pub stream: OutputStream,
    /// Text since the previous chunk.
    pub text: String,
}

impl ToolOutput {
    /// A chunk of text from `stream`.
    pub fn new(stream: OutputStream, text: impl Into<String>) -> Self {
        Self {
            stream,
            text: text.into(),
        }
    }
}

/// How long a tool may still run.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deadline {
    /// Time left when this item was sent, in milliseconds.
    pub left_ms: u64,
    /// The whole time limit in milliseconds.
    pub limit_ms: u64,
}

impl Deadline {
    /// A deadline with `left_ms` left of a total `limit_ms`.
    pub fn new(left_ms: u64, limit_ms: u64) -> Self {
        Self { left_ms, limit_ms }
    }
}

/// One live update. Missing fields leave earlier values unchanged.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolProgress {
    /// Output chunks in the order they arrived.
    pub output: Vec<ToolOutput>,
    /// The latest one-line description of the work.
    pub status: Option<String>,
    /// The fraction complete, from zero to one.
    pub done: Option<f64>,
    /// How long the tool may still run.
    pub deadline: Option<Deadline>,
    /// Namespaced extensions.
    pub ext: Ext,
}

impl ToolProgress {
    /// An empty update.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an output chunk.
    pub fn with_output(mut self, stream: OutputStream, text: impl Into<String>) -> Self {
        self.output.push(ToolOutput::new(stream, text));
        self
    }

    /// Sets a one-line description of the current work.
    pub fn with_status(mut self, text: impl Into<String>) -> Self {
        self.status = Some(text.into());
        self
    }

    /// Sets the fraction complete, clamped to 0..=1. NaN is ignored.
    pub fn with_done(mut self, done: f64) -> Self {
        if let Some(done) = crate::progress::fraction(done) {
            self.done = Some(done);
        }
        self
    }

    /// Sets the remaining time and the whole limit.
    pub fn with_deadline(mut self, deadline: Deadline) -> Self {
        self.deadline = Some(deadline);
        self
    }
}

/// Progress attributed to one running tool call by the driver.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolUpdate {
    /// The id of the running call.
    pub call_id: String,
    /// The progress since the previous update.
    pub progress: ToolProgress,
}

impl ToolUpdate {
    /// A live update for the call named by `call_id`.
    pub fn new(call_id: impl Into<String>, progress: ToolProgress) -> Self {
        Self {
            call_id: call_id.into(),
            progress,
        }
    }
}

/// What happened to a tool call.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToolActivity {
    /// The gates allowed the call. The host reports it as allowed before forwarding it.
    Started(ToolCall),
    /// The running call reported progress, which the driver relays from
    /// the call's stream between the host's `Started` and `Finished`.
    Progress(ToolUpdate),
    /// The host reports the result and elapsed time, including interruptions.
    Finished(ToolRun),
    /// The call did not run: a gate denied it, aw refused it, or the model
    /// asked for a tool it was not offered. Only older drivers that report
    /// their own activity may send this after [`ToolActivity::Started`].
    Refused(ToolRefusal),
}

/// Something that happened in the session, for output hooks to show or
/// record. Completions are not events: they stream to
/// [`Output::render`](crate::Output::render).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    /// The session started; no turn has run yet.
    SessionStart,
    /// The session is ending, also when it ends with an error.
    SessionEnd,
    /// A turn started: the driver received the user's message.
    TurnStart,
    /// The turn ended, also when it failed.
    TurnEnd,
    /// What happened to a tool call.
    Tool(ToolActivity),
    /// A failure that ended the turn. A completion's own failure is not
    /// repeated here: it is the error event of the stream `render` shows.
    Error(Error),
    /// An event of another kind.
    Custom(Custom),
}

impl Message {
    /// A message from `role` with `parts`.
    pub fn new(role: Role, parts: Vec<Part>) -> Self {
        Self { role, parts }
    }

    /// A user message with one text part.
    ///
    /// ```
    /// let message = aw::Message::user("hello");
    /// assert_eq!(message.text(), "hello");
    /// ```
    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, vec![Part::Text(text.into())])
    }

    /// An assistant message with one text part.
    pub fn assistant(text: impl Into<String>) -> Self {
        Self::new(Role::Assistant, vec![Part::Text(text.into())])
    }

    /// A message holding the results of tool calls.
    pub fn tool_results(results: impl IntoIterator<Item = ToolResult>) -> Self {
        Self::new(Role::Tool, results.into_iter().map(Part::ToolResult).collect())
    }

    /// The message's text parts, joined.
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The tool calls in the message.
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.parts.iter().filter_map(|part| match part {
            Part::ToolCall(call) => Some(call),
            _ => None,
        })
    }

    /// Whether the message has no content worth keeping.
    pub fn is_empty(&self) -> bool {
        self.parts.iter().all(|part| match part {
            Part::Text(text) => text.is_empty(),
            Part::Thinking(thinking) => thinking.text.is_empty() && thinking.signature.is_none(),
            Part::RedactedThinking(data) => data.is_empty(),
            _ => false,
        })
    }
}

impl Request {
    /// A request for `messages` with no system prompt, tools, parameters or
    /// metadata.
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            system: Vec::new(),
            messages,
            tools: Vec::new(),
            params: Vec::new(),
            meta: Vec::new(),
        }
    }

    /// The request with `block` added to the system prompt.
    pub fn with_system(mut self, block: impl Into<String>) -> Self {
        self.system.push(block.into());
        self
    }

    /// The request offering `tool` too.
    pub fn with_tool(mut self, tool: ToolSpec) -> Self {
        self.tools.push(tool);
        self
    }

    /// The request offering `tools` too.
    pub fn with_tools(mut self, tools: impl IntoIterator<Item = ToolSpec>) -> Self {
        self.tools.extend(tools);
        self
    }

    /// The request with model parameter `name` set to `value`, replacing
    /// any earlier value.
    pub fn with_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        self.params.retain(|(key, _)| *key != name);
        self.params.push((name, value.into()));
        self
    }

    /// The request with metadata `key` set to the JSON `value`.
    pub fn with_meta(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        self.meta.retain(|(name, _)| *name != key);
        self.meta.push((key, value.into()));
        self
    }

    /// The value of the model parameter `name`, such as `max-tokens`.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Whether the request offers a tool named `name`.
    pub fn offers(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool.name == name)
    }
}

impl Usage {
    /// `input_tokens` read and `output_tokens` written, with nothing else
    /// known.
    pub fn new(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            ..Self::default()
        }
    }

    /// With input tokens read from and written to the provider's cache.
    pub fn with_cache(mut self, read: Option<u64>, write: Option<u64>) -> Self {
        self.cache_read_tokens = read;
        self.cache_write_tokens = write;
        self
    }

    /// With the model that served the request.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// With the cost in US dollars.
    pub fn with_cost_usd(mut self, cost: f64) -> Self {
        self.cost_usd = Some(cost);
        self
    }

    /// With the output tokens spent reasoning.
    pub fn with_reasoning_tokens(mut self, tokens: u64) -> Self {
        self.reasoning_tokens = Some(tokens);
        self
    }

    /// With extension `key` set to the JSON `value`.
    pub fn with_ext(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.ext.push((key.into(), value.into()));
        self
    }

    /// With the provider that served the request, such as `anthropic`,
    /// `openai` or `ollama`, as extension `aw.provider`.
    ///
    /// ```
    /// let usage = aw::Usage::new(12, 40).with_provider("anthropic");
    /// assert_eq!(usage.provider().as_deref(), Some("anthropic"));
    /// assert_eq!(aw::ext_get(&usage.ext, "aw.provider"), Some("\"anthropic\""));
    /// ```
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        set_ext(&mut self.ext, PROVIDER, json_string(&provider.into()));
        self
    }

    /// The provider that served the request, from extension `aw.provider`,
    /// when the model hook says.
    pub fn provider(&self) -> Option<String> {
        ext_json(&self.ext, PROVIDER)
    }
}

/// The extension of [`Usage`] naming the provider.
const PROVIDER: &str = "aw.provider";
/// The extension of [`ModelInfo`] holding its context window.
const CONTEXT_WINDOW: &str = "aw.context-window";
/// The extension of [`ModelInfo`] holding its prices.
const PRICING: &str = "aw.pricing";
/// The extension of [`ToolSpec`] holding the tool's effect.
const EFFECT: &str = "aw.effect";
/// The extension of [`Question`] holding the tool call a gate asks about.
const TOOL_CALL: &str = "aw.tool-call";
/// The extension of [`Question`] listing the keys that take effect only
/// after Enter.
const CONFIRM: &str = "aw.confirm";
/// The extension of [`ToolResult`] marking a call the user interrupted.
const INTERRUPTED: &str = "aw.interrupted";

/// Sets extension `key` to `value`, replacing what it held.
fn set_ext(ext: &mut Ext, key: &str, value: String) {
    ext.retain(|(name, _)| name != key);
    ext.push((key.to_string(), value));
}

/// The value of extension `key`, decoded from JSON; `None` when it is
/// missing or does not decode.
fn ext_json<T: DeserializeOwned>(ext: &Ext, key: &str) -> Option<T> {
    ext_get(ext, key).and_then(|value| serde_json::from_str(value).ok())
}

fn json_string(text: &str) -> String {
    serde_json::Value::String(text.to_string()).to_string()
}

impl CheckRequest {
    /// A check of `call`, with nothing else known about it.
    pub fn new(call: ToolCall) -> Self {
        Self {
            call,
            spec: None,
            origin: None,
            ext: Vec::new(),
        }
    }

    /// The request with the spec of the tool called.
    pub fn with_spec(mut self, spec: ToolSpec) -> Self {
        self.spec = Some(spec);
        self
    }

    /// The request with who made the call, when not the model directly.
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    /// The request with extension `key` set to the JSON `value`.
    pub fn with_ext(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.ext.push((key.into(), value.into()));
        self
    }
}

impl ToolCall {
    /// Reports live progress while this call runs. Calls made with
    /// [`ToolCall::new`] have no reader and ignore progress.
    pub fn progress(&self) -> Progress {
        self.progress.clone()
    }

    /// A call `id` of tool `name` with the JSON object `arguments`.
    ///
    /// ```
    /// let call = aw::ToolCall::new("1", "read_file", r#"{"path":"a.txt"}"#);
    /// assert_eq!(call.name, "read_file");
    /// ```
    pub fn new(id: impl Into<String>, name: impl Into<String>, arguments: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
            progress: Progress::default(),
        }
    }

    /// The arguments, decoded.
    ///
    /// ```
    /// #[derive(serde::Deserialize)]
    /// struct Args { path: String }
    ///
    /// let call = aw::ToolCall::new("1", "read_file", r#"{"path":"a.txt"}"#);
    /// assert_eq!(call.args::<Args>().unwrap().path, "a.txt");
    /// ```
    pub fn args<T: DeserializeOwned>(&self) -> Result<T> {
        let arguments = if self.arguments.trim().is_empty() {
            "{}"
        } else {
            &self.arguments
        };
        serde_json::from_str(arguments)
            .map_err(|error| Error::InvalidInput(format!("arguments of `{}`: {error}", self.name)))
    }

    /// A short, one-line description of what the call acts on, for display:
    /// its first string argument, such as a path or a command.
    ///
    /// ```
    /// let call = aw::ToolCall::new("1", "read_file", r#"{"path":"src/main.rs"}"#);
    /// assert_eq!(call.summary().as_deref(), Some("src/main.rs"));
    /// ```
    pub fn summary(&self) -> Option<String> {
        let arguments: serde_json::Value = serde_json::from_str(&self.arguments).ok()?;
        let first = arguments.as_object()?.values().find_map(serde_json::Value::as_str)?;
        let line = first.lines().next().unwrap_or_default().trim();
        (!line.is_empty()).then(|| line.to_string())
    }
}

impl Blob {
    /// `data` of media type `mime`.
    pub fn new(mime: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            mime: mime.into(),
            data,
        }
    }
}

impl Thinking {
    /// Reasoning with no signature.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            signature: None,
        }
    }

    /// The reasoning with the provider's signature over it.
    pub fn with_signature(mut self, signature: impl Into<String>) -> Self {
        self.signature = Some(signature.into());
        self
    }
}

impl ToolResult {
    /// A successful result of the call `call_id`, with `parts` as its
    /// content: text, images and other content.
    pub fn new(call_id: impl Into<String>, parts: Vec<ResultPart>) -> Self {
        Self {
            call_id: call_id.into(),
            content: parts,
            is_error: false,
            status: None,
            ext: Vec::new(),
        }
    }

    /// A successful result of the call `call_id`, with one text part.
    pub fn ok(call_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self::new(call_id, vec![ResultPart::Text(text.into())])
    }

    /// A failed result of the call `call_id`, with one text part, which the
    /// model sees and can recover from.
    pub fn error(call_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self::ok(call_id, text).failed()
    }

    /// The result marked as failed.
    pub fn failed(mut self) -> Self {
        self.is_error = true;
        self
    }

    /// The text parts of the result, one per line.
    ///
    /// ```
    /// assert_eq!(aw::ToolResult::ok("1", "done").text(), "done");
    /// ```
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|part| match part {
                ResultPart::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The result with `status`: how the call ended, in a few words the
    /// output shows beside the call, such as `exit 101`. Models never see it.
    ///
    /// ```
    /// let result = aw::ToolResult::error("1", "tests failed").with_status("exit 101");
    /// assert_eq!(result.status.as_deref(), Some("exit 101"));
    /// ```
    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    /// The result of the call `call_id` when the user interrupted the turn
    /// before it returned: a failed result that says so, with the status
    /// `interrupted` and the extension `aw.interrupted`, which output hooks
    /// show as interrupted rather than failed.
    ///
    /// ```
    /// let result = aw::ToolResult::interrupted("1");
    /// assert!(result.is_error && result.is_interrupted());
    /// assert!(!aw::ToolResult::error("1", "no such file").is_interrupted());
    /// ```
    pub fn interrupted(call_id: impl Into<String>) -> Self {
        let mut result = Self::error(call_id, "[interrupted by the user]").with_status("interrupted");
        set_ext(&mut result.ext, INTERRUPTED, "true".to_string());
        result
    }

    /// Whether the call was interrupted before it returned: extension
    /// `aw.interrupted` is `true`.
    pub fn is_interrupted(&self) -> bool {
        ext_json(&self.ext, INTERRUPTED).unwrap_or(false)
    }

    /// The result with extension `key` set to the JSON `value`.
    pub fn with_ext(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.ext.push((key.into(), value.into()));
        self
    }
}

impl ModelInfo {
    /// The model `id`.
    ///
    /// ```
    /// let model = aw::ModelInfo::new("small-1").with_label("Small");
    /// assert_eq!(model.label.as_deref(), Some("Small"));
    /// ```
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: None,
            ext: Ext::new(),
        }
    }

    /// Names it for people.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Adds extension `key` with the JSON `value`.
    pub fn with_ext(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.ext.push((key.into(), value.into()));
        self
    }

    /// With the most tokens a request to the model may hold, as extension
    /// `aw.context-window`.
    ///
    /// ```
    /// let model = aw::ModelInfo::new("m").with_context_window(200_000);
    /// assert_eq!(model.context_window(), Some(200_000));
    /// ```
    pub fn with_context_window(mut self, tokens: u64) -> Self {
        set_ext(&mut self.ext, CONTEXT_WINDOW, tokens.to_string());
        self
    }

    /// The most tokens a request to the model may hold, from extension
    /// `aw.context-window`, when the backend knows it.
    pub fn context_window(&self) -> Option<u64> {
        ext_json(&self.ext, CONTEXT_WINDOW)
    }

    /// With what the model costs, as extension `aw.pricing`.
    pub fn with_pricing(mut self, pricing: &Pricing) -> Self {
        if let Ok(value) = serde_json::to_string(pricing) {
            set_ext(&mut self.ext, PRICING, value);
        }
        self
    }

    /// What the model costs, from extension `aw.pricing`, when the backend
    /// knows it.
    pub fn pricing(&self) -> Option<Pricing> {
        ext_json(&self.ext, PRICING)
    }
}

impl Pricing {
    /// `input` and `output` US dollars per million tokens, with cached
    /// input priced as `input`.
    pub fn new(input: f64, output: f64) -> Self {
        Self {
            input,
            output,
            cache_read: None,
            cache_write: None,
        }
    }

    /// With the prices of input read from and written to the cache.
    pub fn with_cache(mut self, read: Option<f64>, write: Option<f64>) -> Self {
        self.cache_read = read;
        self.cache_write = write;
        self
    }
}

impl ToolSpec {
    /// A tool whose arguments are described by `T`'s JSON Schema.
    ///
    /// ```
    /// #[derive(schemars::JsonSchema)]
    /// struct Args {
    ///     /// The file to read.
    ///     path: String,
    /// }
    ///
    /// let spec = aw::ToolSpec::new::<Args>("read_file", "Reads a file.");
    /// assert!(spec.input_schema.contains("The file to read."));
    /// ```
    pub fn new<T: schemars::JsonSchema>(name: impl Into<String>, description: impl Into<String>) -> Self {
        let mut schema = schemars::schema_for!(T);
        schema.remove("$schema");
        schema.remove("title");
        Self::with_schema(name, description, schema.as_value().to_string())
    }

    /// A tool that takes no arguments.
    pub fn without_args(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::with_schema(name, description, r#"{"type":"object","properties":{}}"#)
    }

    /// A tool whose arguments are described by the JSON Schema `schema`.
    pub fn with_schema(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: input_schema.into(),
            ext: Vec::new(),
        }
    }

    /// The spec with the tool's effect, as extension `aw.effect`.
    ///
    /// ```
    /// use aw::{Effect, ToolSpec};
    ///
    /// let spec = ToolSpec::without_args("time", "The current time.").with_effect(Effect::Pure);
    /// assert_eq!(spec.effect(), Effect::Pure);
    /// assert_eq!(aw::ext_get(&spec.ext, "aw.effect"), Some("\"pure\""));
    /// ```
    pub fn with_effect(mut self, effect: Effect) -> Self {
        set_ext(&mut self.ext, EFFECT, json_string(effect.name()));
        self
    }

    /// The tool's effect, from extension `aw.effect`: [`Effect::Once`] when
    /// it is missing or not one this SDK knows.
    pub fn effect(&self) -> Effect {
        match ext_json::<String>(&self.ext, EFFECT).as_deref() {
            Some("pure") => Effect::Pure,
            Some("idempotent") => Effect::Idempotent,
            _ => Effect::Once,
        }
    }

    /// The spec with extension `key` set to the JSON `value`.
    pub fn with_ext(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.ext.push((key.into(), value.into()));
        self
    }
}

impl Choice {
    /// An answer picked by pressing `key`, shown as `label`.
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
        }
    }
}

impl Question {
    /// A question with no choices yet.
    ///
    /// ```
    /// let question = aw::Question::new("Allow write_file?")
    ///     .choice("y", "yes")
    ///     .choice("n", "no")
    ///     .default_choice("n");
    /// assert_eq!(question.choices.len(), 2);
    /// ```
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            choices: Vec::new(),
            default_key: None,
            source: None,
            ext: Vec::new(),
        }
    }

    /// The question with who asks it, such as a hook or a thread, for the
    /// prompt to show.
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Adds a choice the user picks by pressing `key`.
    pub fn choice(mut self, key: impl Into<String>, label: impl Into<String>) -> Self {
        self.choices.push(Choice::new(key, label));
        self
    }

    /// Makes `key` the answer when the user just presses Enter.
    pub fn default_choice(mut self, key: impl Into<String>) -> Self {
        self.default_key = Some(key.into());
        self
    }

    /// The question with the tool call it asks about, as extension
    /// `aw.tool-call`: a gate sets it so the prompt shows the call's
    /// arguments with [`display::CallView`](crate::display::CallView), and a
    /// protocol hook passes them to its client. The arguments are kept
    /// whole and unescaped: whoever shows them escapes them.
    ///
    /// ```
    /// let call = aw::ToolCall::new("1", "gh", r#"{"args":["issue","list"]}"#);
    /// let question = aw::Question::new("Allow gh?").with_tool_call(&call);
    /// assert_eq!(question.tool_call(), Some(call));
    /// ```
    pub fn with_tool_call(mut self, call: &ToolCall) -> Self {
        // The arguments are JSON by nature: an object when they parse as
        // one, the text itself when a model sent something else.
        let arguments = match serde_json::from_str::<serde_json::Value>(&call.arguments) {
            Ok(object @ serde_json::Value::Object(_)) => object,
            _ => serde_json::Value::String(call.arguments.clone()),
        };
        let value = serde_json::json!({"id": call.id, "name": call.name, "arguments": arguments});
        set_ext(&mut self.ext, TOOL_CALL, value.to_string());
        self
    }

    /// The tool call the question asks about, from extension
    /// `aw.tool-call`, when a gate set it. Its name and arguments are the
    /// model's: show them only through
    /// [`display::CallView`](crate::display::CallView).
    pub fn tool_call(&self) -> Option<ToolCall> {
        let value: serde_json::Value = ext_json(&self.ext, TOOL_CALL)?;
        let arguments = match value.get("arguments") {
            Some(serde_json::Value::String(text)) => text.clone(),
            Some(serde_json::Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        Some(ToolCall::new(
            value.get("id")?.as_str()?,
            value.get("name")?.as_str()?,
            arguments,
        ))
    }

    /// Makes the answer `key` take effect only after the user also presses
    /// Enter, as extension `aw.confirm`: for an answer that reaches further
    /// than this one question, such as "always", so that a key typed ahead
    /// for something else cannot give it. A prompt hook that does not know
    /// the extension takes the key at once.
    ///
    /// ```
    /// let question = aw::Question::new("Allow shell?")
    ///     .choice("y", "yes")
    ///     .choice("a", "always")
    ///     .confirm_choice("a");
    /// assert!(question.needs_confirm("a"));
    /// assert!(!question.needs_confirm("y"));
    /// ```
    pub fn confirm_choice(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        let mut keys: Vec<String> = ext_json(&self.ext, CONFIRM).unwrap_or_default();
        if !keys.contains(&key) {
            keys.push(key);
        }
        set_ext(&mut self.ext, CONFIRM, serde_json::json!(keys).to_string());
        self
    }

    /// Whether the answer `key` takes effect only after Enter, from
    /// extension `aw.confirm`.
    pub fn needs_confirm(&self, key: &str) -> bool {
        ext_json::<Vec<String>>(&self.ext, CONFIRM).is_some_and(|keys| keys.iter().any(|k| k == key))
    }

    /// The question with extension `key` set to the JSON `value`.
    pub fn with_ext(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.ext.push((key.into(), value.into()));
        self
    }
}

impl ToolRun {
    /// `call` ran for `duration_ms` and gave `result`.
    pub fn new(call: ToolCall, result: ToolResult, duration_ms: u64) -> Self {
        Self {
            call,
            result,
            duration_ms,
        }
    }
}

impl ToolRefusal {
    /// `call` was refused for `reason`.
    pub fn new(call: ToolCall, reason: impl Into<String>) -> Self {
        Self {
            call,
            reason: reason.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_carries_the_tool_call_it_asks_about() {
        let call = ToolCall::new("call_1", "gh", r#"{"args":["issue","list"]}"#);
        let question = Question::new("Allow gh?").with_tool_call(&call).with_tool_call(&call);
        assert_eq!(question.ext.len(), 1, "set once");
        assert_eq!(
            ext_get(&question.ext, "aw.tool-call"),
            Some(r#"{"id":"call_1","name":"gh","arguments":{"args":["issue","list"]}}"#)
        );
        assert_eq!(question.tool_call(), Some(call));
        // Arguments a model sent that are not an object stay as they are.
        let broken = ToolCall::new("call_2", "t", "{\"path\": ");
        assert_eq!(Question::new("?").with_tool_call(&broken).tool_call(), Some(broken));
        let empty = ToolCall::new("call_3", "t", "");
        assert_eq!(Question::new("?").with_tool_call(&empty).tool_call(), Some(empty));
        assert_eq!(Question::new("?").tool_call(), None);
        assert_eq!(Question::new("?").with_ext("aw.tool-call", "7").tool_call(), None);
        let question = Question::new("?")
            .confirm_choice("a")
            .confirm_choice("a")
            .confirm_choice("b");
        assert_eq!(question.ext, [("aw.confirm".to_string(), r#"["a","b"]"#.to_string())]);
        assert!(question.needs_confirm("a") && question.needs_confirm("b"));
        assert!(!question.needs_confirm("y"));
        assert!(!Question::new("?").with_ext("aw.confirm", "7").needs_confirm("a"));
    }

    #[test]
    fn an_interrupted_result_is_a_marked_failure() {
        let result = ToolResult::interrupted("call_1");
        assert!(result.is_error && result.is_interrupted());
        assert_eq!(result.status.as_deref(), Some("interrupted"));
        assert_eq!(ext_get(&result.ext, "aw.interrupted"), Some("true"));
        assert!(!ToolResult::error("call_1", "boom").is_interrupted());
        assert!(
            !ToolResult::ok("call_1", "x")
                .with_ext("aw.interrupted", "false")
                .is_interrupted()
        );
    }

    #[test]
    fn summaries_take_the_first_line_of_the_first_string() {
        let call = |arguments: &str| ToolCall::new("1", "t", arguments);
        assert_eq!(
            call(r#"{"n":3,"command":"cargo test\nmore"}"#).summary().as_deref(),
            Some("cargo test")
        );
        assert_eq!(call("{}").summary(), None);
        assert_eq!(call("not json").summary(), None);
    }

    #[test]
    fn empty_arguments_decode_as_an_empty_object() {
        #[derive(serde::Deserialize)]
        struct None {}
        let call = ToolCall::new("1", "t", "");
        assert!(call.args::<None>().is_ok());
        let bad = ToolCall::new("1", "t", "[1]");
        assert!(
            matches!(bad.args::<None>(), Err(Error::InvalidInput(message)) if message.starts_with("arguments of `t`"))
        );
    }

    #[test]
    fn tool_schemas_drop_the_meta_keys() {
        #[derive(schemars::JsonSchema)]
        #[allow(dead_code)]
        struct Args {
            /// Where.
            path: String,
        }
        let spec = ToolSpec::new::<Args>("t", "d");
        let schema: serde_json::Value = serde_json::from_str(&spec.input_schema).unwrap();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["path"]["description"], "Where.");
        assert!(schema.get("$schema").is_none() && schema.get("title").is_none());
    }

    #[test]
    fn a_tools_effect_round_trips() {
        for (effect, json) in [
            (Effect::Pure, r#""pure""#),
            (Effect::Idempotent, r#""idempotent""#),
            (Effect::Once, r#""once""#),
        ] {
            // Setting it again replaces it.
            let spec = ToolSpec::without_args("t", "d")
                .with_effect(Effect::Idempotent)
                .with_effect(effect);
            assert_eq!(spec.ext, [("aw.effect".to_string(), json.to_string())]);
            assert_eq!(spec.effect(), effect);
            // Serialized on its own, it is the value of the key.
            assert_eq!(serde_json::to_string(&effect).unwrap(), json);
            // It crosses the boundary to the host and back.
            let sent = crate::bindings::types::ToolSpec::from(spec.clone());
            assert_eq!(ToolSpec::from(sent), spec);
        }
    }

    #[test]
    fn a_missing_or_unknown_effect_is_once() {
        let spec = ToolSpec::without_args("t", "d");
        assert_eq!(spec.effect(), Effect::Once);
        assert_eq!(Effect::default(), Effect::Once);
        for value in [
            r#""sometimes""#,
            r#""Pure""#,
            "pure",
            r#"{"pure":null}"#,
            r#"["pure"]"#,
            "true",
            "",
        ] {
            assert_eq!(
                spec.clone().with_ext("aw.effect", value).effect(),
                Effect::Once,
                "{value}"
            );
        }
    }

    #[test]
    fn empty_messages() {
        assert!(Message::new(Role::Assistant, vec![Part::Text(String::new())]).is_empty());
        assert!(!Message::user("x").is_empty());
    }

    #[test]
    fn usage_names_its_provider_once() {
        let usage = Usage::new(1, 2).with_provider("openai").with_provider("ollama");
        assert_eq!(usage.provider().as_deref(), Some("ollama"));
        assert_eq!(usage.ext.len(), 1);
        assert_eq!(Usage::new(1, 2).provider(), None);
        assert_eq!(Usage::new(1, 2).with_ext("aw.provider", "7").provider(), None);
    }

    #[test]
    fn model_info_reads_its_window_and_prices() {
        let model = ModelInfo::new("m")
            .with_ext("aw.context-window", "128000")
            .with_ext("aw.pricing", r#"{"input":1.25,"output":10,"cache-read":0.125}"#);
        assert_eq!(model.context_window(), Some(128_000));
        let pricing = model.pricing().unwrap();
        assert_eq!((pricing.input, pricing.output), (1.25, 10.0));
        assert_eq!((pricing.cache_read, pricing.cache_write), (Some(0.125), None));
        let bad = ModelInfo::new("m")
            .with_ext("aw.context-window", "\"lots\"")
            .with_ext("aw.pricing", "{}");
        assert_eq!((bad.context_window(), bad.pricing()), (None, None));
        let written = ModelInfo::new("m").with_pricing(&Pricing::new(1.0, 2.0));
        assert_eq!(
            ext_get(&written.ext, "aw.pricing"),
            Some(r#"{"input":1.0,"output":2.0}"#)
        );
    }

    #[test]
    fn builders_replace_params_and_meta() {
        let req = Request::new(Vec::new())
            .with_param("max-tokens", "1")
            .with_param("max-tokens", "2")
            .with_meta("aw.purpose", "\"title\"");
        assert_eq!(req.params, [("max-tokens".to_string(), "2".to_string())]);
        assert_eq!(ext_get(&req.meta, "aw.purpose"), Some("\"title\""));
        assert_eq!(ext_get(&req.meta, "aw.thread"), None);
    }
}
