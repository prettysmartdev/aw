//! Fake model APIs on loopback, Anthropic and OpenAI, answering from SSE
//! fixtures.

use crate::loopback::{Loopback, Reply, Request};

impl Request {
    /// The conversation as one line per content block, `role: kind text`,
    /// for snapshots. Reads Anthropic and OpenAI request bodies alike.
    pub fn transcript(&self) -> String {
        let mut lines = Vec::new();
        for block in self.body["system"].as_array().into_iter().flatten() {
            lines.push(format!("system: {}", block["text"].as_str().unwrap_or_default()));
        }
        for message in self.body["messages"].as_array().into_iter().flatten() {
            let role = message["role"].as_str().unwrap_or_default();
            match &message["content"] {
                serde_json::Value::String(text) if role == "tool" => lines.push(format!("tool: tool_result {text:?}")),
                serde_json::Value::String(text) => lines.push(format!("{role}: text {text:?}")),
                content => {
                    for block in content.as_array().into_iter().flatten() {
                        lines.push(format!("{role}: {}", describe(block)));
                    }
                }
            }
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                let function = &call["function"];
                lines.push(format!(
                    "{role}: tool_use {} {}",
                    function["name"].as_str().unwrap_or_default(),
                    function["arguments"].as_str().unwrap_or_default()
                ));
            }
        }
        lines.join("\n")
    }
}

fn describe(block: &serde_json::Value) -> String {
    match block["type"].as_str().unwrap_or_default() {
        "text" => format!("text {:?}", block["text"].as_str().unwrap_or_default()),
        "thinking" => format!("thinking {:?}", block["thinking"].as_str().unwrap_or_default()),
        "tool_use" => format!(
            "tool_use {} {}",
            block["name"].as_str().unwrap_or_default(),
            block["input"]
        ),
        "tool_result" => {
            let error = if block["is_error"].as_bool() == Some(true) {
                " error"
            } else {
                ""
            };
            let text = match &block["content"] {
                serde_json::Value::String(text) => text.clone(),
                parts => parts
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str())
                    .collect(),
            };
            format!("tool_result{error} {text:?}")
        }
        other => other.to_string(),
    }
}

/// A loopback Anthropic API answering each request with the next
/// [`Reply`]. Once the replies run out it answers `500`. It answers the
/// model list apart, with `404` until [`FakeAnthropic::with_models`] says
/// otherwise.
pub struct FakeAnthropic(Loopback);

impl FakeAnthropic {
    /// Starts a fake answering with `replies`, in order.
    pub fn start(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self(Loopback::start(
            replies,
            Reply::error(500, "api_error", "the fake has no more replies"),
            Reply::error(404, "not_found_error", "the fake lists no models"),
        ))
    }

    /// Answers `GET /v1/models` with `reply`.
    pub fn with_models(self, reply: Reply) -> Self {
        self.0.set_models(reply);
        self
    }

    /// The requests for the model list received so far.
    pub fn model_requests(&self) -> Vec<Request> {
        self.0.model_requests()
    }

    /// `127.0.0.1:<port>`, for the hook's `http` permission.
    pub fn address(&self) -> &str {
        self.0.address()
    }

    /// `http://127.0.0.1:<port>`, for the hook's `base_url`.
    pub fn url(&self) -> String {
        format!("http://{}", self.0.address())
    }

    /// The requests received so far.
    pub fn requests(&self) -> Vec<Request> {
        self.0.requests()
    }

    /// Answers with `replies` after those it has, as for a reply that
    /// needs the fake's address.
    pub fn push(&self, replies: impl IntoIterator<Item = Reply>) {
        self.0.push(replies);
    }
}

/// A loopback OpenAI Chat Completions API answering each request with the
/// next [`Reply`]. Once the replies run out it answers `500`. It answers the
/// model list apart, with `404` until [`FakeOpenAi::with_models`] says
/// otherwise.
pub struct FakeOpenAi(Loopback);

impl FakeOpenAi {
    /// Starts a fake answering with `replies`, in order.
    pub fn start(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self(Loopback::start(
            replies,
            Reply::openai_error(500, "server_error", "the fake has no more replies"),
            Reply::openai_error(404, "not_found", "the fake lists no models"),
        ))
    }

    /// Answers `GET /v1/models` with `reply`.
    pub fn with_models(self, reply: Reply) -> Self {
        self.0.set_models(reply);
        self
    }

    /// The requests for the model list received so far.
    pub fn model_requests(&self) -> Vec<Request> {
        self.0.model_requests()
    }

    /// `127.0.0.1:<port>`, for the hook's `http` permission.
    pub fn address(&self) -> &str {
        self.0.address()
    }

    /// `http://127.0.0.1:<port>/v1`, for the hook's `base_url`.
    pub fn url(&self) -> String {
        format!("http://{}/v1", self.0.address())
    }

    /// The requests received so far.
    pub fn requests(&self) -> Vec<Request> {
        self.0.requests()
    }
}
