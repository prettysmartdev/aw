//! The client's lines: `response.create` requests, checked against the
//! part of Open Responses aw supports, and `aw:approval_response`.
//!
//! A request aw cannot honour is refused whole, with the WebSocket
//! transport's `error` envelope, before a response starts.

use aw::{Blob, Message, Part, Role};
use base64::Engine as _;
use serde_json::{Map, Value, json};

/// The fields of `response.create` aw honours. Every other field of
/// `CreateResponse`, when not `null`, is `unsupported_parameter`.
const SUPPORTED: &[&str] = &[
    "type",
    "input",
    "instructions",
    "previous_response_id",
    "metadata",
    "store",
    "model",
    "tool_choice",
];

/// What the client asks for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ClientLine {
    /// Start a response.
    Create(Create),
    /// The answer to an `aw:approval_request`.
    Approval {
        /// The request's id.
        id: String,
        /// The key of the choice.
        choice: String,
    },
}

/// A `response.create` request aw can run.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Create {
    /// The new user message.
    pub(crate) message: Message,
    /// Earlier messages a first request carries, to seed the conversation.
    pub(crate) history: Vec<Message>,
    /// The turn's instructions, for its system prompt only.
    pub(crate) instructions: Option<String>,
    /// The response it continues.
    pub(crate) previous_response_id: Option<String>,
    /// Echoed in the response.
    pub(crate) metadata: Value,
    /// Echoed in the response; aw keeps its session as configured.
    pub(crate) store: bool,
    /// The model the client names, if any.
    pub(crate) model: Option<String>,
}

/// A refusal, as the transport's `error` envelope.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Refusal {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) param: Option<String>,
}

impl Refusal {
    pub(crate) fn invalid(message: impl Into<String>, param: Option<&str>) -> Self {
        Self {
            status: 400,
            code: "invalid_request",
            message: message.into(),
            param: param.map(str::to_string),
        }
    }

    pub(crate) fn unsupported(param: &str, message: impl Into<String>) -> Self {
        Self {
            status: 400,
            code: "unsupported_parameter",
            message: message.into(),
            param: Some(param.to_string()),
        }
    }

    /// The envelope, as one JSON object.
    pub(crate) fn envelope(&self) -> Value {
        json!({
            "type": "error",
            "status": self.status,
            "error": {
                "type": "invalid_request_error",
                "code": self.code,
                "message": self.message,
                "param": self.param,
            },
        })
    }
}

/// Reads one line from the client. `first` says whether no response ran
/// yet, when earlier messages may seed the conversation.
pub(crate) fn parse(line: &str, first: bool) -> Result<ClientLine, Refusal> {
    let value: Value =
        serde_json::from_str(line).map_err(|error| Refusal::invalid(format!("the line is not JSON: {error}"), None))?;
    let Value::Object(object) = value else {
        return Err(Refusal::invalid("the line is not a JSON object", None));
    };
    match object.get("type").and_then(Value::as_str) {
        Some("response.create") => create(&object, first).map(ClientLine::Create),
        Some("aw:approval_response") => approval(&object),
        Some(other) => Err(Refusal::invalid(
            format!("unknown event type `{other}`: send `response.create`"),
            Some("type"),
        )),
        None => Err(Refusal::invalid("the line has no `type`", Some("type"))),
    }
}

fn approval(object: &Map<String, Value>) -> Result<ClientLine, Refusal> {
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Refusal::invalid(format!("`aw:approval_response` needs `{key}`"), Some(key)))
    };
    Ok(ClientLine::Approval {
        id: text("id")?,
        choice: text("choice")?,
    })
}

fn create(object: &Map<String, Value>, first: bool) -> Result<Create, Refusal> {
    for (key, value) in object {
        if SUPPORTED.contains(&key.as_str()) || value.is_null() {
            continue;
        }
        let message = match key.as_str() {
            "stream" | "stream_options" | "background" => {
                format!("`{key}` is not sent over this transport: every response streams")
            }
            "tools" => "aw runs its own tools; client tools are not supported".to_string(),
            "max_output_tokens" => "aw uses the model's own output limit; set it in the manifest".to_string(),
            _ => format!("`{key}` is not supported by aw"),
        };
        if key == "tools" && value.as_array().is_some_and(Vec::is_empty) {
            continue;
        }
        return Err(Refusal::unsupported(key, message));
    }
    if let Some(choice) = object.get("tool_choice").filter(|value| !value.is_null())
        && choice.as_str() != Some("auto")
    {
        return Err(Refusal::unsupported(
            "tool_choice",
            "aw lets the model choose its tools: only `auto` is supported",
        ));
    }
    let text = |key: &str| -> Result<Option<String>, Refusal> {
        match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(Refusal::invalid(format!("`{key}` must be a string"), Some(key))),
        }
    };
    let metadata = match object.get("metadata") {
        None | Some(Value::Null) => json!({}),
        Some(Value::Object(map)) if map.values().all(Value::is_string) => Value::Object(map.clone()),
        Some(_) => {
            return Err(Refusal::invalid(
                "`metadata` must be an object of strings",
                Some("metadata"),
            ));
        }
    };
    let store = match object.get("store") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(store)) => *store,
        Some(_) => return Err(Refusal::invalid("`store` must be true or false", Some("store"))),
    };
    let (history, message) = input(object.get("input"), first)?;
    Ok(Create {
        message,
        history,
        instructions: text("instructions")?,
        previous_response_id: text("previous_response_id")?,
        metadata,
        store,
        model: text("model")?,
    })
}

/// The new user message, and the earlier messages before it.
fn input(input: Option<&Value>, first: bool) -> Result<(Vec<Message>, Message), Refusal> {
    let items = match input {
        None | Some(Value::Null) => return Err(Refusal::invalid("`input` is required", Some("input"))),
        Some(Value::String(text)) => return Ok((Vec::new(), Message::user(text.clone()))),
        Some(Value::Array(items)) => items,
        Some(_) => {
            return Err(Refusal::invalid(
                "`input` must be a string or a list of items",
                Some("input"),
            ));
        }
    };
    let mut messages = items
        .iter()
        .enumerate()
        .map(|(index, item)| item_message(item, index))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(message) = messages.pop().filter(|message| message.role == Role::User) else {
        return Err(Refusal::invalid(
            "the last input item must be a user message",
            Some("input"),
        ));
    };
    if !messages.is_empty() && !first {
        return Err(Refusal::invalid(
            "after the first response, send only the new user message; earlier items are already in the session",
            Some("input"),
        ));
    }
    Ok((messages, message))
}

fn item_message(item: &Value, index: usize) -> Result<Message, Refusal> {
    let param = format!("input[{index}]");
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("message");
    match kind {
        "message" => {}
        "function_call" | "function_call_output" => {
            return Err(Refusal::unsupported(
                &param,
                format!("`{kind}` items are not supported: aw runs its own tools"),
            ));
        }
        other => {
            return Err(Refusal::unsupported(
                &param,
                format!("`{other}` items are not supported"),
            ));
        }
    }
    let role = match item.get("role").and_then(Value::as_str) {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        Some(other) => {
            return Err(Refusal::unsupported(
                &format!("{param}.role"),
                format!("`{other}` messages are not supported: give instructions with `instructions`"),
            ));
        }
        None => return Err(Refusal::invalid("a message needs a `role`", Some(&param))),
    };
    let parts = match item.get("content") {
        Some(Value::String(text)) => vec![Part::Text(text.clone())],
        Some(Value::Array(parts)) => parts
            .iter()
            .enumerate()
            .map(|(part, content)| content_part(content, &format!("{param}.content[{part}]")))
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(Refusal::invalid(
                "a message needs `content`: a string or a list of parts",
                Some(&param),
            ));
        }
    };
    Ok(Message::new(role, parts))
}

fn content_part(content: &Value, param: &str) -> Result<Part, Refusal> {
    match content.get("type").and_then(Value::as_str) {
        Some("input_text" | "output_text") => content
            .get("text")
            .and_then(Value::as_str)
            .map(|text| Part::Text(text.to_string()))
            .ok_or_else(|| Refusal::invalid("a text part needs `text`", Some(param))),
        Some("input_image") => {
            let url = content.get("image_url").and_then(Value::as_str).unwrap_or_default();
            image(url).ok_or_else(|| {
                Refusal::unsupported(
                    param,
                    "images are taken as base64 data URLs (`data:image/png;base64,…`) only",
                )
            })
        }
        Some(other) => Err(Refusal::unsupported(
            param,
            format!("`{other}` content is not supported"),
        )),
        None => Err(Refusal::invalid("a content part needs a `type`", Some(param))),
    }
}

/// An image from a base64 data URL.
fn image(url: &str) -> Option<Part> {
    let rest = url.strip_prefix("data:")?;
    let (mime, data) = rest.split_once(";base64,")?;
    if !mime.starts_with("image/") {
        return None;
    }
    let data = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    Some(Part::Blob(Blob::new(mime, data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(line: &str) -> Create {
        match parse(line, true) {
            Ok(ClientLine::Create(create)) => create,
            other => panic!("{other:?}"),
        }
    }

    fn refused(line: &str, first: bool) -> Refusal {
        match parse(line, first) {
            Err(refusal) => refusal,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_string_input_is_a_user_message() {
        let request = create(
            r#"{"type":"response.create","input":"hi","instructions":"be brief","metadata":{"k":"v"},"store":false,"model":"m","tool_choice":"auto","tools":[]}"#,
        );
        assert_eq!(request.message, Message::user("hi"));
        assert_eq!(request.instructions.as_deref(), Some("be brief"));
        assert_eq!(request.metadata, json!({"k": "v"}));
        assert!(!request.store);
        assert_eq!(request.model.as_deref(), Some("m"));
        assert!(request.history.is_empty());
    }

    #[test]
    fn items_carry_text_images_and_a_first_history() {
        let request = create(
            r#"{"type":"response.create","input":[
                {"type":"message","role":"user","content":"what is 2+2?"},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"4"}]},
                {"type":"message","role":"user","content":[{"type":"input_text","text":"and this?"},{"type":"input_image","image_url":"data:image/png;base64,AAEC","detail":"auto"}]}
            ]}"#,
        );
        assert_eq!(request.history.len(), 2);
        assert_eq!(request.history[1].role, Role::Assistant);
        assert_eq!(
            request.message.parts,
            [
                Part::Text("and this?".into()),
                Part::Blob(Blob::new("image/png", vec![0, 1, 2]))
            ]
        );
        let later = refused(
            r#"{"type":"response.create","input":[{"role":"user","content":"a"},{"role":"user","content":"b"}]}"#,
            false,
        );
        assert_eq!(later.param.as_deref(), Some("input"));
    }

    #[test]
    fn what_aw_cannot_honour_is_refused_by_name() {
        for (line, param) in [
            (r#"{"type":"response.create","input":"x","stream":true}"#, "stream"),
            (
                r#"{"type":"response.create","input":"x","background":true}"#,
                "background",
            ),
            (
                r#"{"type":"response.create","input":"x","tools":[{"type":"function","name":"f"}]}"#,
                "tools",
            ),
            (
                r#"{"type":"response.create","input":"x","tool_choice":"required"}"#,
                "tool_choice",
            ),
            (
                r#"{"type":"response.create","input":"x","temperature":0.2}"#,
                "temperature",
            ),
            (
                r#"{"type":"response.create","input":"x","max_output_tokens":10}"#,
                "max_output_tokens",
            ),
            (
                r#"{"type":"response.create","input":"x","conversation":"c"}"#,
                "conversation",
            ),
            (
                r#"{"type":"response.create","input":[{"type":"function_call_output","call_id":"c","output":"o"}]}"#,
                "input[0]",
            ),
            (
                r#"{"type":"response.create","input":[{"role":"user","content":[{"type":"input_image","image_url":"https://x/y.png"}]}]}"#,
                "input[0].content[0]",
            ),
            (
                r#"{"type":"response.create","input":[{"role":"system","content":"x"}]}"#,
                "input[0].role",
            ),
        ] {
            let refusal = refused(line, true);
            assert_eq!(refusal.code, "unsupported_parameter", "{line}");
            assert_eq!(refusal.param.as_deref(), Some(param), "{line}");
        }
        assert_eq!(
            create(r#"{"type":"response.create","input":"x","temperature":null}"#).message,
            Message::user("x")
        );
    }

    #[test]
    fn bad_lines_are_invalid_requests() {
        for line in [
            "not json",
            "[1]",
            r#"{"input":"x"}"#,
            r#"{"type":"session.update"}"#,
            r#"{"type":"response.create"}"#,
            r#"{"type":"response.create","input":5}"#,
            r#"{"type":"response.create","input":"x","metadata":{"k":1}}"#,
        ] {
            let refusal = refused(line, true);
            assert_eq!((refusal.status, refusal.code), (400, "invalid_request"), "{line}");
        }
        let envelope = refused("nope", true).envelope();
        assert_eq!(envelope["type"], "error");
        assert_eq!(envelope["error"]["code"], "invalid_request");
    }

    #[test]
    fn approvals_name_their_request_and_choice() {
        assert_eq!(
            parse(r#"{"type":"aw:approval_response","id":"appr_1","choice":"y"}"#, false),
            Ok(ClientLine::Approval {
                id: "appr_1".into(),
                choice: "y".into()
            })
        );
    }
}
