//! What the service is sent and gives back, as JSON with WIT names: the
//! shapes of `conversation.jsonl`, with blobs inline. Writing gives the same
//! bytes for the same value; reading refuses anything it does not know.

use std::borrow::Cow;
use std::io;

use aw::{Effect, ModelEvent, Request, ToolResult};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as BASE64, STANDARD_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use sha2::{Digest, Sha256};

use crate::sent::{self, ModelCall, hex};

/// Values of the SDK's open types that this version has no JSON for.
const NOT_KNOWN: &str = "it holds data of a kind this version of the journal does not know";

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Model,
    Tool,
}

#[derive(Serialize)]
struct Begin<'a> {
    kind: Kind,
    key: &'a str,
    name: Option<&'a str>,
    effect: Option<Effect>,
    input: Box<RawValue>,
    input_sha256: String,
}

#[derive(Serialize)]
struct End<'a, T> {
    kind: Kind,
    key: &'a str,
    output: T,
}

#[derive(Serialize)]
struct ToolInput<'a> {
    id: &'a str,
    name: &'a str,
    arguments: Box<RawValue>,
}

#[derive(Serialize)]
struct ModelInput<'a> {
    /// Left out, like `tools`, when it is that of the base.
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<&'a [String]>,
    messages: Messages<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Spec<'a>>>,
    params: &'a [(String, String)],
    meta: &'a [(String, String)],
}

/// The answer to a request for the history. Fields beside `messages` are
/// ignored, as in the answer to `begin`; the messages are read strictly.
#[derive(Deserialize)]
struct History<'a> {
    messages: Vec<Message<'a>>,
}

/// The conversation of a model call, without what the service has.
#[derive(Serialize)]
struct Messages<'a> {
    base: Option<Base<'a>>,
    /// The messages after those of `base`.
    new: Vec<Box<RawValue>>,
    /// The chain over all of them.
    sha256: String,
}

/// The first `count` messages of the call `key`, over which the chain is
/// `sha256`.
#[derive(Serialize)]
struct Base<'a> {
    key: &'a str,
    count: usize,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Message<'a> {
    role: Role,
    parts: Vec<Part<'a>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Role {
    User,
    Assistant,
    Tool,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct Spec<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a str,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    ext: &'a [(String, String)],
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum Part<'a> {
    Text {
        text: Cow<'a, str>,
    },
    ToolCall(Call),
    ToolResult(Told),
    /// Only written: in a history each result has its content.
    #[serde(rename = "tool-result", skip_deserializing)]
    Stored(Reference<'a>),
    Blob(Blob),
    Thinking {
        text: Cow<'a, str>,
        signature: Option<Cow<'a, str>>,
    },
    RedactedThinking {
        data: Cow<'a, str>,
    },
    Custom(Custom),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

/// A `tool-result` in a message: what the model is told, so written without
/// the `status`, which is for the user and says `replayed` in a rerun.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Told {
    call_id: String,
    content: Vec<ResultPart>,
    is_error: bool,
    #[serde(default, skip_serializing)]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ext: Vec<(String, String)>,
}

/// A `tool-result` in a model call that the service has: the output stored
/// for the tool call `stored`, without its `status`.
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct Reference<'a> {
    call_id: &'a str,
    stored: String,
}

impl Told {
    /// The SHA-256 of the result as the model is told it, in base64: equal
    /// for the result of a tool call and that part of a conversation.
    fn digest(&self) -> Result<String, String> {
        let mut hash = Hashing(Sha256::new());
        serde_json::to_writer(&mut hash, self).map_err(unwritten)?;
        Ok(STANDARD_NO_PAD.encode(hash.0.finalize()))
    }
}

/// Hashes what is written to it.
struct Hashing(Sha256);

impl io::Write for Hashing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl From<Outcome> for Told {
    fn from(outcome: Outcome) -> Self {
        Self {
            call_id: outcome.call_id,
            content: outcome.content,
            is_error: outcome.is_error,
            status: outcome.status,
            ext: outcome.ext,
        }
    }
}

/// A `tool-result`, as the output of a tool call.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Outcome {
    call_id: String,
    content: Vec<ResultPart>,
    is_error: bool,
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ext: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum ResultPart {
    Text { text: String },
    Blob(Blob),
    Custom(Custom),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    mime: String,
    #[serde(with = "base64_text")]
    data: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Custom {
    #[serde(rename = "custom-type")]
    kind: String,
    data: String,
}

/// A `model-event`. An `error` has no form: a completion that failed is
/// never stored.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum Event {
    TextDelta { text: String },
    ThinkingDelta { text: String },
    ToolCall(Call),
    Usage(Usage),
    Stop { reason: StopReason },
    ThinkingSignature { signature: String },
    RedactedThinking { data: String },
    Custom(Custom),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    model: Option<String>,
    cost_usd: Option<f64>,
    reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ext: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    Other(String),
}

mod base64_text {
    use super::{BASE64, Engine};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(data))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        BASE64
            .decode(text)
            .map_err(|_| D::Error::custom("the `data` of a blob is not base64"))
    }
}

/// The body of `begin` for `call`.
pub(crate) fn begin_tool(key: &str, call: &aw::ToolCall, effect: Effect) -> Result<Vec<u8>, String> {
    // The arguments are JSON by nature, so they stay as the model wrote
    // them; what is not JSON is sent as a string.
    let arguments = match serde_json::from_str::<Box<RawValue>>(&call.arguments) {
        Ok(json) => json,
        Err(_) => to_raw_value(&call.arguments).map_err(unwritten)?,
    };
    let input = ToolInput {
        id: &call.id,
        name: &call.name,
        arguments,
    };
    begin(Kind::Tool, key, Some(&call.name), Some(effect), &input)
}

/// The body of `begin` for the completion of `req`, and what the service has
/// once it accepts it. What `req` has in common with `base` is left out. `stored` finds the tool call whose stored result is the one
/// of the call with this id and digest.
pub(crate) fn begin_model(
    key: &str,
    req: &Request,
    base: Option<&sent::Base>,
    mut stored: impl FnMut(&str, &str) -> Option<String>,
) -> Result<(Vec<u8>, ModelCall), String> {
    let mut all = ModelCall::after(key, req, base);
    let changed_system = base.is_none_or(|base| base.call.system != req.system);
    let changed_tools = base.is_none_or(|base| base.call.tools != req.tools);
    let tools = req.tools.iter().map(|tool| Spec {
        name: &tool.name,
        description: &tool.description,
        input_schema: &tool.input_schema,
        ext: &tool.ext,
    });
    let named = base.map(|base| Base {
        key: base.call.key(),
        count: base.count,
        sha256: all.chain().hex(),
    });
    let mut new = Vec::new();
    for added in req.messages.iter().skip(base.map_or(0, |base| base.count)) {
        let written = to_raw_value(&message(added, &mut stored)?).map_err(unwritten)?;
        all.push(added, written.get().as_bytes());
        new.push(written);
    }
    let input = ModelInput {
        system: changed_system.then_some(req.system.as_slice()),
        messages: Messages {
            base: named,
            new,
            sha256: all.chain().hex(),
        },
        tools: changed_tools.then(|| tools.collect()),
        params: &req.params,
        meta: &req.meta,
    };
    let body = begin(Kind::Model, key, req.param("model"), None, &input)?;
    Ok((body, all))
}

fn begin(
    kind: Kind,
    key: &str,
    name: Option<&str>,
    effect: Option<Effect>,
    input: &impl Serialize,
) -> Result<Vec<u8>, String> {
    let input = to_raw_value(input).map_err(unwritten)?;
    let input_sha256 = sha256(input.get().as_bytes());
    write(&Begin {
        kind,
        key,
        name,
        effect,
        input,
        input_sha256,
    })
}

/// The body of `end` for a tool call, and the digest of its result.
pub(crate) fn end_tool(key: &str, result: &ToolResult) -> Result<(Vec<u8>, String), String> {
    let end = End {
        kind: Kind::Tool,
        key,
        output: outcome(result)?,
    };
    let body = write(&end)?;
    let digest = Told::from(end.output).digest()?;
    Ok((body, digest))
}

/// The body of `end` for a model call.
pub(crate) fn end_model(key: &str, events: &[ModelEvent]) -> Result<Vec<u8>, String> {
    write(&End {
        kind: Kind::Model,
        key,
        output: events.iter().map(event).collect::<Result<Vec<_>, _>>()?,
    })
}

/// The tool result a stored `output` is, and its digest.
pub(crate) fn read_result(output: &str) -> Result<(ToolResult, String), String> {
    let stored: Outcome = serde_json::from_str(output).map_err(|error| error.to_string())?;
    let told = Told::from(stored);
    let digest = told.digest()?;
    Ok((result(told), digest))
}

/// The messages the `body` of an answer has, oldest first.
pub(crate) fn read_history(body: &[u8]) -> Result<Vec<aw::Message>, String> {
    let History { messages } = serde_json::from_slice(body).map_err(|error| error.to_string())?;
    messages.into_iter().map(read_message).collect()
}

fn read_message(message: Message<'_>) -> Result<aw::Message, String> {
    let role = match message.role {
        Role::User => aw::Role::User,
        Role::Assistant => aw::Role::Assistant,
        Role::Tool => aw::Role::Tool,
    };
    let parts = message.parts.into_iter().map(read_part);
    Ok(aw::Message::new(role, parts.collect::<Result<_, _>>()?))
}

fn read_part(part: Part<'_>) -> Result<aw::Part, String> {
    Ok(match part {
        Part::Text { text } => aw::Part::Text(text.into_owned()),
        Part::ToolCall(call) => aw::Part::ToolCall(aw::ToolCall::new(call.id, call.name, call.arguments)),
        Part::ToolResult(told) => aw::Part::ToolResult(result(told)),
        Part::Blob(blob) => aw::Part::Blob(aw::Blob::new(blob.mime, blob.data)),
        Part::Thinking { text, signature } => {
            let mut thinking = aw::Thinking::new(text);
            thinking.signature = signature.map(Cow::into_owned);
            aw::Part::Thinking(thinking)
        }
        Part::RedactedThinking { data } => aw::Part::RedactedThinking(data.into_owned()),
        Part::Custom(custom) => aw::Part::Custom(aw::Custom::new(custom.kind, custom.data)),
        Part::Stored(_) => return Err(NOT_KNOWN.to_string()),
    })
}

fn result(told: Told) -> ToolResult {
    let parts = told
        .content
        .into_iter()
        .map(|part| match part {
            ResultPart::Text { text } => aw::ResultPart::Text(text),
            ResultPart::Blob(blob) => aw::ResultPart::Blob(aw::Blob::new(blob.mime, blob.data)),
            ResultPart::Custom(custom) => aw::ResultPart::Custom(aw::Custom::new(custom.kind, custom.data)),
        })
        .collect();
    let mut result = ToolResult::new(told.call_id, parts);
    result.is_error = told.is_error;
    result.status = told.status;
    result.ext = told.ext;
    result
}

/// The model's events a stored `output` is.
pub(crate) fn read_events(output: &str) -> Result<Vec<ModelEvent>, String> {
    let stored: Vec<Event> = serde_json::from_str(output).map_err(|error| error.to_string())?;
    if !stored.iter().any(|event| matches!(event, Event::Stop { .. })) {
        return Err("it has no `stop` event, so it is not a whole answer".to_string());
    }
    Ok(stored
        .into_iter()
        .map(|event| match event {
            Event::TextDelta { text } => ModelEvent::TextDelta(text),
            Event::ThinkingDelta { text } => ModelEvent::ThinkingDelta(text),
            Event::ToolCall(call) => ModelEvent::ToolCall(aw::ToolCall::new(call.id, call.name, call.arguments)),
            Event::Usage(stored) => {
                let mut usage = aw::Usage::new(stored.input_tokens, stored.output_tokens)
                    .with_cache(stored.cache_read_tokens, stored.cache_write_tokens);
                usage.model = stored.model;
                usage.cost_usd = stored.cost_usd;
                usage.reasoning_tokens = stored.reasoning_tokens;
                usage.ext = stored.ext;
                ModelEvent::Usage(usage)
            }
            Event::Stop { reason } => ModelEvent::Stop(match reason {
                StopReason::EndTurn => aw::StopReason::EndTurn,
                StopReason::ToolUse => aw::StopReason::ToolUse,
                StopReason::MaxTokens => aw::StopReason::MaxTokens,
                StopReason::Refusal => aw::StopReason::Refusal,
                StopReason::Other(reason) => aw::StopReason::Other(reason),
            }),
            Event::ThinkingSignature { signature } => ModelEvent::ThinkingSignature(signature),
            Event::RedactedThinking { data } => ModelEvent::RedactedThinking(data),
            Event::Custom(custom) => ModelEvent::Custom(aw::Custom::new(custom.kind, custom.data)),
        })
        .collect())
}

fn message<'a>(
    message: &'a aw::Message,
    stored: &mut impl FnMut(&str, &str) -> Option<String>,
) -> Result<Message<'a>, String> {
    let role = match message.role {
        aw::Role::User => Role::User,
        aw::Role::Assistant => Role::Assistant,
        aw::Role::Tool => Role::Tool,
        _ => return Err(NOT_KNOWN.to_string()),
    };
    let parts = message
        .parts
        .iter()
        .map(|each| part(each, stored))
        .collect::<Result<_, _>>()?;
    Ok(Message { role, parts })
}

fn part<'a>(part: &'a aw::Part, stored: &mut impl FnMut(&str, &str) -> Option<String>) -> Result<Part<'a>, String> {
    Ok(match part {
        aw::Part::Text(text) => Part::Text { text: text.into() },
        aw::Part::ToolCall(asked) => Part::ToolCall(call(asked)),
        aw::Part::ToolResult(result) => {
            let told = Told::from(outcome(result)?);
            match stored(&result.call_id, &told.digest()?) {
                Some(stored) => Part::Stored(Reference {
                    call_id: &result.call_id,
                    stored,
                }),
                None => Part::ToolResult(told),
            }
        }
        aw::Part::Blob(data) => Part::Blob(blob(data)),
        aw::Part::Thinking(thinking) => Part::Thinking {
            text: Cow::from(&thinking.text),
            signature: thinking.signature.as_deref().map(Cow::from),
        },
        aw::Part::RedactedThinking(data) => Part::RedactedThinking { data: data.into() },
        aw::Part::Custom(data) => Part::Custom(custom(data)),
        _ => return Err(NOT_KNOWN.to_string()),
    })
}

fn outcome(result: &ToolResult) -> Result<Outcome, String> {
    let content = result
        .content
        .iter()
        .map(|part| {
            Ok(match part {
                aw::ResultPart::Text(text) => ResultPart::Text { text: text.clone() },
                aw::ResultPart::Blob(data) => ResultPart::Blob(blob(data)),
                aw::ResultPart::Custom(data) => ResultPart::Custom(custom(data)),
                _ => return Err(NOT_KNOWN.to_string()),
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(Outcome {
        call_id: result.call_id.clone(),
        content,
        is_error: result.is_error,
        status: result.status.clone(),
        ext: result.ext.clone(),
    })
}

fn event(event: &ModelEvent) -> Result<Event, String> {
    Ok(match event {
        ModelEvent::TextDelta(text) => Event::TextDelta { text: text.clone() },
        ModelEvent::ThinkingDelta(text) => Event::ThinkingDelta { text: text.clone() },
        ModelEvent::ToolCall(asked) => Event::ToolCall(call(asked)),
        ModelEvent::Usage(usage) => Event::Usage(Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            model: usage.model.clone(),
            cost_usd: usage.cost_usd,
            reasoning_tokens: usage.reasoning_tokens,
            ext: usage.ext.clone(),
        }),
        ModelEvent::Stop(reason) => Event::Stop {
            reason: match reason {
                aw::StopReason::EndTurn => StopReason::EndTurn,
                aw::StopReason::ToolUse => StopReason::ToolUse,
                aw::StopReason::MaxTokens => StopReason::MaxTokens,
                aw::StopReason::Refusal => StopReason::Refusal,
                aw::StopReason::Other(reason) => StopReason::Other(reason.clone()),
                _ => return Err(NOT_KNOWN.to_string()),
            },
        },
        ModelEvent::ThinkingSignature(signature) => Event::ThinkingSignature {
            signature: signature.clone(),
        },
        ModelEvent::RedactedThinking(data) => Event::RedactedThinking { data: data.clone() },
        ModelEvent::Custom(data) => Event::Custom(custom(data)),
        _ => return Err(NOT_KNOWN.to_string()),
    })
}

fn call(call: &aw::ToolCall) -> Call {
    Call {
        id: call.id.clone(),
        name: call.name.clone(),
        arguments: call.arguments.clone(),
    }
}

fn blob(blob: &aw::Blob) -> Blob {
    Blob {
        mime: blob.mime.clone(),
        data: blob.data.clone(),
    }
}

fn custom(custom: &aw::Custom) -> Custom {
    Custom {
        kind: custom.r#type.clone(),
        data: custom.data.clone(),
    }
}

fn write(body: &impl Serialize) -> Result<Vec<u8>, String> {
    serde_json::to_vec(body).map_err(unwritten)
}

fn unwritten(error: serde_json::Error) -> String {
    format!("it could not be written as JSON: {error}")
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use aw::{Message as SdkMessage, Part as SdkPart, ResultPart as SdkResultPart, ToolCall, ToolSpec};

    use super::*;

    fn text(body: Result<Vec<u8>, String>) -> String {
        String::from_utf8(body.unwrap()).unwrap()
    }

    /// The `begin` of a call whose service has no result.
    fn begin(key: &str, req: &Request, base: Option<&sent::Base>) -> (String, ModelCall) {
        let (body, all) = begin_model(key, req, base, |_, _| None).unwrap();
        (text(Ok(body)), all)
    }

    /// The first `count` messages of `call`.
    fn on(call: ModelCall, count: usize) -> sent::Base {
        let call = std::rc::Rc::new(call);
        sent::Base { call, count }
    }

    /// The parsed `input.messages` of `body`.
    fn messages(body: &str) -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(body).unwrap()["input"]["messages"].clone()
    }

    /// Checks `input_sha256` against the bytes of `input` in `body`, and
    /// returns the body without it.
    fn without_hash(body: &str) -> String {
        let start = body.find(r#""input":"#).unwrap() + r#""input":"#.len();
        let end = body.rfind(r#","input_sha256":""#).unwrap();
        let hash = sha256(&body.as_bytes()[start..end]);
        assert_eq!(body[end..], format!(r#","input_sha256":"{hash}"}}"#));
        format!("{}}}", &body[..end])
    }

    #[test]
    fn a_tool_call_begins_with_its_arguments_as_the_model_wrote_them() {
        let body = |arguments: &str| {
            let call = ToolCall::new("c1", "add", arguments);
            without_hash(&text(begin_tool("c1#2", &call, Effect::Idempotent)))
        };
        let with = |arguments: &str| {
            format!(
                r#"{{"kind":"tool","key":"c1#2","name":"add","effect":"idempotent","input":{{"id":"c1","name":"add","arguments":{arguments}}}}}"#
            )
        };
        // No key is reordered and no number is rounded.
        let exact = r#"{"b": 1.10, "a": 123456789012345678901234567890}"#;
        assert_eq!(body(exact), with(exact));
        assert_eq!(body(r#"{"path": "#), with(r#""{\"path\": ""#));
        assert_eq!(body(""), with(r#""""#));
    }

    #[test]
    fn the_hash_is_the_sha256_of_the_input_as_sent() {
        let call = ToolCall::new("c1", "t", "{}");
        let body: serde_json::Value = serde_json::from_slice(&begin_tool("c1", &call, Effect::Once).unwrap()).unwrap();
        // printf '{"id":"c1","name":"t","arguments":{}}' | sha256sum
        assert_eq!(
            body["input_sha256"],
            sha256(br#"{"id":"c1","name":"t","arguments":{}}"#)
        );
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_model_call_begins_with_the_request_in_wit_names() {
        let result = ToolResult::new(
            "c1",
            vec![
                SdkResultPart::Text("ok".into()),
                SdkResultPart::Blob(aw::Blob::new("image/png", vec![1, 2, 3])),
                SdkResultPart::Custom(aw::Custom::new("a.b", "7")),
            ],
        )
        .with_status("exit 0")
        .with_ext("x.y", "true");
        let mut replayed = result.clone();
        replayed.status = Some("exit 0, replayed".into());
        let req = Request::new(vec![
            SdkMessage::user("hi"),
            SdkMessage::new(
                aw::Role::Assistant,
                vec![
                    SdkPart::Thinking(aw::Thinking::new("hm").with_signature("sig")),
                    SdkPart::RedactedThinking("enc".into()),
                    SdkPart::ToolCall(ToolCall::new("c1", "t", r#"{"a":1}"#)),
                ],
            ),
            SdkMessage::tool_results([result]),
            SdkMessage::new(
                aw::Role::User,
                vec![
                    SdkPart::Blob(aw::Blob::new("image/gif", vec![255])),
                    SdkPart::Custom(aw::Custom::new("c.d", "{}")),
                ],
            ),
        ])
        .with_system("Be brief.")
        .with_tool(ToolSpec::without_args("t", "Does it.").with_effect(Effect::Pure))
        .with_tool(ToolSpec::without_args("u", "Undoes it."))
        .with_param("max-tokens", "5")
        .with_meta("aw.purpose", "\"title\"");
        let expected = concat!(
            r#"{"kind":"model","key":"model/1","name":null,"effect":null,"input":{"system":["Be brief."],"messages":{"base":null,"new":["#,
            r#"{"role":"user","parts":[{"type":"text","text":"hi"}]},"#,
            r#"{"role":"assistant","parts":[{"type":"thinking","text":"hm","signature":"sig"},{"type":"redacted-thinking","data":"enc"},{"type":"tool-call","id":"c1","name":"t","arguments":"{\"a\":1}"}]},"#,
            r#"{"role":"tool","parts":[{"type":"tool-result","call-id":"c1","content":[{"type":"text","text":"ok"},{"type":"blob","mime":"image/png","data":"AQID"},{"type":"custom","custom-type":"a.b","data":"7"}],"is-error":false,"ext":[["x.y","true"]]}]},"#,
            r#"{"role":"user","parts":[{"type":"blob","mime":"image/gif","data":"/w=="},{"type":"custom","custom-type":"c.d","data":"{}"}]}],"sha256":"CHAIN"},"#,
            r#""tools":[{"name":"t","description":"Does it.","input-schema":"{\"type\":\"object\",\"properties\":{}}","ext":[["aw.effect","\"pure\""]]},{"name":"u","description":"Undoes it.","input-schema":"{\"type\":\"object\",\"properties\":{}}"}],"#,
            r#""params":[["max-tokens","5"]],"meta":[["aw.purpose","\"title\""]]}}"#,
        );
        let (body, all) = begin("model/1", &req, None);
        assert_eq!(without_hash(&body), expected.replace("CHAIN", &all.chain().hex()));
        assert_eq!(begin("model/1", &req, None).0, body);
        let mut rerun = req.clone();
        rerun.messages[2] = SdkMessage::tool_results([replayed]);
        assert_eq!(begin("model/1", &rerun, None).0, body, "a status changes nothing");
        let named = begin("model/1", &req.with_param("model", "m-1"), None).0;
        assert!(named.contains(r#""name":"m-1""#), "{named}");
    }

    fn says(texts: &[&str]) -> Request {
        Request::new(texts.iter().copied().map(SdkMessage::user).collect())
    }

    #[test]
    fn a_call_is_written_against_its_base() {
        let user = |text: &str| serde_json::json!({"role": "user", "parts": [{"type": "text", "text": text}]});
        for (texts, count, new) in [
            // Appended to, the same, cut, changed in the middle, another one.
            (&["a", "b", "c"][..], 2, vec![user("c")]),
            (&["a", "b"], 2, vec![]),
            (&["a"], 1, vec![]),
            (&["a", "x", "b"], 1, vec![user("x"), user("b")]),
            (&["x"], 0, vec![user("x")]),
        ] {
            let base = on(begin("model/1", &says(&["a", "b"]), None).1, count);
            let (body, _) = begin("model/2", &says(texts), Some(&base));
            let (whole, all) = begin("model/2", &says(texts), None);
            let common = begin("model/1", &says(&texts[..count]), None).1;
            assert_eq!(
                messages(&body),
                serde_json::json!({
                    "base": {"key": "model/1", "count": count, "sha256": common.chain().hex()},
                    "new": new,
                    "sha256": all.chain().hex(),
                }),
                "{texts:?}"
            );
            assert_eq!(
                messages(&whole)["sha256"],
                messages(&body)["sha256"],
                "however it is split"
            );
        }
        assert_eq!(
            messages(&begin("model/1", &says(&[]), None).0),
            serde_json::json!({"base": null, "new": [], "sha256": "0".repeat(64)})
        );
    }

    #[test]
    fn the_system_prompt_and_the_tools_are_left_out_when_the_base_has_them() {
        let req = |system: &str, tool: &str| {
            says(&["a"])
                .with_system(system)
                .with_tool(ToolSpec::without_args(tool, "A tool."))
        };
        let sent = |req: &Request, base: Option<&sent::Base>| {
            let body: serde_json::Value = serde_json::from_str(&begin("model/2", req, base).0).unwrap();
            let input = body["input"].as_object().unwrap().clone();
            (input.contains_key("system"), input.contains_key("tools"))
        };
        assert_eq!(sent(&says(&[]), None), (true, true), "also when there are none");
        let base = on(begin("model/1", &req("s", "t"), None).1, 1);
        assert_eq!(sent(&req("s", "t"), Some(&base)), (false, false));
        assert_eq!(sent(&req("x", "t"), Some(&base)), (true, false));
        assert_eq!(sent(&req("s", "x"), Some(&base)), (false, true));
        assert_eq!(sent(&says(&["a"]), Some(&base)), (true, true));
    }

    #[test]
    fn a_result_the_service_has_is_named_and_not_repeated() {
        let result = ToolResult::new("c1", vec![SdkResultPart::Text("ok".into())]).with_ext("k", "1");
        let (_, digest) = end_tool("c1#2", &result.clone().with_status("exit 0")).unwrap();
        let written = |result: ToolResult| {
            let req = Request::new(vec![SdkMessage::tool_results([result])]);
            let (body, _) = begin_model("model/2", &req, None, |id, asked| {
                (id == "c1" && asked == digest).then(|| "c1#2".to_string())
            })
            .unwrap();
            messages(&text(Ok(body)))["new"][0]["parts"][0].to_string()
        };
        let named = r#"{"type":"tool-result","call-id":"c1","stored":"c1#2"}"#;
        assert_eq!(written(result.clone().with_status("exit 0, replayed")), named);
        let mut failed = result.clone();
        failed.is_error = true;
        let mut other = result.clone();
        other.call_id = "c2".into();
        for changed in [failed, other, result.with_ext("l", "2"), ToolResult::error("c1", "no")] {
            assert!(written(changed).contains(r#""content":["#));
        }
    }

    fn output(body: Result<Vec<u8>, String>) -> String {
        let body: serde_json::Value = serde_json::from_slice(&body.unwrap()).unwrap();
        body["output"].to_string()
    }

    #[test]
    fn every_event_round_trips() {
        let usage = aw::Usage::new(1, 2)
            .with_cache(Some(3), None)
            .with_model("m")
            .with_cost_usd(0.25)
            .with_provider("p");
        let mut events = vec![
            ModelEvent::TextDelta("a".into()),
            ModelEvent::ThinkingDelta("b".into()),
            ModelEvent::ThinkingSignature("c".into()),
            ModelEvent::RedactedThinking("d".into()),
            ModelEvent::ToolCall(ToolCall::new("1", "t", "{")),
            ModelEvent::Custom(aw::Custom::new("x.y", "[]")),
            ModelEvent::Usage(usage),
            ModelEvent::Usage(aw::Usage::new(1, 2).with_reasoning_tokens(1)),
        ];
        for reason in [
            aw::StopReason::EndTurn,
            aw::StopReason::ToolUse,
            aw::StopReason::MaxTokens,
            aw::StopReason::Refusal,
            aw::StopReason::Other("pause".into()),
        ] {
            events.push(ModelEvent::Stop(reason));
        }
        let stored = output(end_model("model/1", &events));
        assert_eq!(
            stored,
            concat!(
                r#"[{"type":"text-delta","text":"a"},{"type":"thinking-delta","text":"b"},{"type":"thinking-signature","signature":"c"},{"type":"redacted-thinking","data":"d"},"#,
                r#"{"type":"tool-call","id":"1","name":"t","arguments":"{"},{"type":"custom","custom-type":"x.y","data":"[]"},"#,
                r#"{"type":"usage","input-tokens":1,"output-tokens":2,"cache-read-tokens":3,"cache-write-tokens":null,"model":"m","cost-usd":0.25,"reasoning-tokens":null,"ext":[["aw.provider","\"p\""]]},"#,
                r#"{"type":"usage","input-tokens":1,"output-tokens":2,"cache-read-tokens":null,"cache-write-tokens":null,"model":null,"cost-usd":null,"reasoning-tokens":1},"#,
                r#"{"type":"stop","reason":"end-turn"},{"type":"stop","reason":"tool-use"},{"type":"stop","reason":"max-tokens"},{"type":"stop","reason":"refusal"},{"type":"stop","reason":{"other":"pause"}}]"#,
            )
        );
        assert_eq!(read_events(&stored), Ok(events));
        assert_eq!(
            end_model("model/1", &[ModelEvent::Error(aw::Error::Unsupported)]),
            Err(NOT_KNOWN.to_string())
        );
    }

    #[test]
    fn every_result_round_trips() {
        let plain = ToolResult::error("c", "no");
        let stored = output(end_tool("c", &plain).map(|(body, _)| body));
        assert_eq!(
            stored,
            r#"{"call-id":"c","content":[{"type":"text","text":"no"}],"is-error":true,"status":null}"#
        );
        let (_, digest) = end_tool("c", &plain).unwrap();
        assert_eq!(read_result(&stored), Ok((plain, digest)));
        let rich = ToolResult::new(
            "c",
            vec![
                SdkResultPart::Blob(aw::Blob::new("a/b", vec![0, 255])),
                SdkResultPart::Custom(aw::Custom::new("x.y", "1")),
            ],
        )
        .with_status("exit 0")
        .with_ext("k", "2");
        let (body, digest) = end_tool("c", &rich).unwrap();
        assert_eq!(read_result(&output(Ok(body))), Ok((rich, digest)));
    }

    /// A history of every kind of part.
    const HISTORY: &str = concat!(
        r#"{"messages":[{"role":"user","parts":[{"type":"text","text":"hi"},{"type":"blob","mime":"image/png","data":"AQID"}]},"#,
        r#"{"role":"assistant","parts":[{"type":"thinking","text":"hm","signature":"sig"},{"type":"thinking","text":"so","signature":null},{"type":"redacted-thinking","data":"enc"},{"type":"tool-call","id":"c1","name":"t","arguments":"{\"a\":1}"}]},"#,
        r#"{"role":"tool","parts":[{"type":"tool-result","call-id":"c1","content":[{"type":"text","text":"ok"},{"type":"blob","mime":"a/b","data":"/w=="}],"is-error":true,"ext":[["x.y","true"]]}]},"#,
        r#"{"role":"user","parts":[{"type":"custom","custom-type":"c.d","data":"{}"}]}]}"#,
    );

    #[test]
    fn a_history_is_read_as_the_messages_of_a_model_call_are_written() {
        let messages = read_history(HISTORY.as_bytes()).unwrap();
        assert_eq!(messages.len(), 4);
        let (body, _) = begin("model/1", &Request::new(messages.clone()), None);
        let written = HISTORY.strip_prefix(r#"{"messages":["#).unwrap();
        let written = written.strip_suffix("]}").unwrap();
        assert!(body.contains(written), "{body}");
        // `conversation.jsonl` and the output of a tool call have a status.
        let with_status = HISTORY.replace(r#""is-error":true"#, r#""is-error":true,"status":"exit 1""#);
        let with_status = read_history(with_status.as_bytes()).unwrap();
        assert_eq!(begin("model/1", &Request::new(with_status), None).0, body);
        assert_eq!(read_history(br#"{"messages":[]}"#), Ok(Vec::new()));
        // What a service adds beside the messages is ignored.
        let more = HISTORY.replacen(r#"{"messages""#, r#"{"run":{"n":[2]},"messages""#, 1);
        assert_eq!(read_history(more.as_bytes()), Ok(messages));
    }

    #[test]
    fn a_history_with_anything_unknown_is_refused_whole() {
        for (from, to, reason) in [
            (
                r#""type":"text","text":"hi""#,
                r#""type":"video","text":"hi""#,
                "unknown variant `video`",
            ),
            (r#""text":"hi""#, r#""text":"hi","lang":"en""#, "unknown field `lang`"),
            (r#""data":"enc""#, r#""data":"enc","n":1"#, "unknown field `n`"),
            (r#""name":"t""#, r#""name":"t","n":1"#, "unknown field `n`"),
            (r#""call-id":"c1""#, r#""call-id":"c1","n":1"#, "unknown field `n`"),
            (r#""data":"AQID""#, r#""sha256":"00""#, "unknown field `sha256`"),
            (r#"{"role":"user""#, r#"{"at":1,"role":"user""#, "unknown field `at`"),
            (r#""role":"user""#, r#""role":"system""#, "unknown variant `system`"),
            (r#"{"messages""#, r#"{"message""#, "missing field `messages`"),
        ] {
            assert!(HISTORY.contains(from), "{from}");
            let error = read_history(HISTORY.replacen(from, to, 1).as_bytes()).unwrap_err();
            assert!(error.contains(reason), "{to}: {error}");
        }
    }

    #[test]
    fn what_is_not_known_is_refused_whole() {
        let stop = r#"{"type":"stop","reason":"end-turn"}"#;
        for (event, reason) in [
            (r#"{"type":"video-delta","text":"x"}"#, "unknown variant `video-delta`"),
            (
                r#"{"type":"text-delta","text":"x","lang":"en"}"#,
                "unknown field `lang`",
            ),
            (
                r#"{"type":"tool-call","id":"1","name":"t","arguments":"{}","x":1}"#,
                "unknown field `x`",
            ),
            (
                r#"{"type":"usage","input-tokens":1,"output-tokens":2,"watts":3}"#,
                "unknown field `watts`",
            ),
            (r#"{"type":"stop","reason":"tired"}"#, "unknown variant `tired`"),
            (r#"{"type":"error","error":"x"}"#, "unknown variant `error`"),
            (r#"{"type":"text-delta"}"#, "missing field `text`"),
        ] {
            let error = read_events(&format!("[{event},{stop}]")).unwrap_err();
            assert!(error.contains(reason), "{event}: {error}");
        }
        assert_eq!(
            read_events(r#"[{"type":"text-delta","text":"x"}]"#),
            Err("it has no `stop` event, so it is not a whole answer".to_string())
        );
        for (part, extra, reason) in [
            (r#"{"type":"audio","data":""}"#, "", "unknown variant `audio`"),
            (r#"{"type":"text","text":"x","n":1}"#, "", "unknown field `n`"),
            (
                r#"{"type":"blob","mime":"a/b","sha256":"00"}"#,
                "",
                "unknown field `sha256`",
            ),
            (
                r#"{"type":"blob","mime":"a/b","data":"?"}"#,
                "",
                "the `data` of a blob is not base64",
            ),
            (r#"{"type":"text","text":"x"}"#, r#","cost":1"#, "unknown field `cost`"),
        ] {
            let error = read_result(&format!(
                r#"{{"call-id":"c","content":[{part}],"is-error":false,"status":null{extra}}}"#
            ))
            .unwrap_err();
            assert!(error.contains(reason), "{part}: {error}");
        }
    }
}
