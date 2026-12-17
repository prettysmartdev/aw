//! Conversions between the SDK's types and the generated bindings, done at
//! every call that crosses the WIT boundary.
//!
//! Each WIT record and variant has a twin in [`crate::types`]. A later
//! contract that adds a field or a case changes only this module and the
//! SDK's types; hook code, which cannot build or match the types
//! exhaustively, keeps compiling.

use crate::bindings::types as wit;
use crate::types::{
    Blob, CheckRequest, Choice, Custom, Deadline, Decision, Event, Message, ModelEvent, ModelInfo, OutputStream, Part,
    Question, Request, ResultPart, Role, StopReason, Thinking, ToolActivity, ToolCall, ToolOutput, ToolProgress,
    ToolRefusal, ToolResult, ToolRun, ToolSpec, ToolUpdate, Usage,
};

/// Converts both ways between an SDK record and its binding, when every
/// field has the same type in both.
macro_rules! record {
    ($sdk:ident { $($field:ident),* $(,)? }) => {
        impl From<wit::$sdk> for $sdk {
            fn from(value: wit::$sdk) -> Self {
                Self { $($field: value.$field),* }
            }
        }

        impl From<$sdk> for wit::$sdk {
            fn from(value: $sdk) -> Self {
                Self { $($field: value.$field),* }
            }
        }
    };
}

/// Lists of convertible values convert element by element.
fn list<A: Into<B>, B>(values: Vec<A>) -> Vec<B> {
    values.into_iter().map(Into::into).collect()
}

impl From<wit::Custom> for Custom {
    fn from(value: wit::Custom) -> Self {
        Self {
            r#type: value.type_,
            data: value.data,
        }
    }
}

impl From<Custom> for wit::Custom {
    fn from(value: Custom) -> Self {
        Self {
            type_: value.r#type,
            data: value.data,
        }
    }
}

impl From<wit::Role> for Role {
    fn from(value: wit::Role) -> Self {
        match value {
            wit::Role::User => Role::User,
            wit::Role::Assistant => Role::Assistant,
            wit::Role::Tool => Role::Tool,
        }
    }
}

impl From<Role> for wit::Role {
    fn from(value: Role) -> Self {
        match value {
            Role::User => wit::Role::User,
            Role::Assistant => wit::Role::Assistant,
            Role::Tool => wit::Role::Tool,
        }
    }
}

record!(ToolSpec {
    name,
    description,
    input_schema,
    ext
});
impl From<wit::ToolCall> for ToolCall {
    fn from(call: wit::ToolCall) -> Self {
        Self::new(call.id, call.name, call.arguments)
    }
}

impl From<ToolCall> for wit::ToolCall {
    fn from(call: ToolCall) -> Self {
        Self {
            id: call.id,
            name: call.name,
            arguments: call.arguments,
        }
    }
}

impl From<wit::ToolOutput> for ToolOutput {
    fn from(chunk: wit::ToolOutput) -> Self {
        let stream = match chunk.stream {
            wit::OutputStream::Stdout => OutputStream::Stdout,
            wit::OutputStream::Stderr => OutputStream::Stderr,
        };
        Self::new(stream, chunk.text)
    }
}

impl From<ToolOutput> for wit::ToolOutput {
    fn from(chunk: ToolOutput) -> Self {
        let stream = match chunk.stream {
            OutputStream::Stdout => wit::OutputStream::Stdout,
            OutputStream::Stderr => wit::OutputStream::Stderr,
        };
        Self {
            stream,
            text: chunk.text,
        }
    }
}

impl From<wit::ToolProgress> for ToolProgress {
    fn from(item: wit::ToolProgress) -> Self {
        Self {
            output: list(item.output),
            status: item.status,
            done: item.done.and_then(crate::progress::fraction),
            deadline: item.deadline.map(|d| Deadline::new(d.left_ms, d.limit_ms)),
            ext: item.ext,
        }
    }
}

impl From<ToolProgress> for wit::ToolProgress {
    fn from(item: ToolProgress) -> Self {
        Self {
            output: list(item.output),
            status: item.status,
            done: item.done.and_then(crate::progress::fraction),
            deadline: item.deadline.map(|d| wit::ToolDeadline {
                left_ms: d.left_ms,
                limit_ms: d.limit_ms,
            }),
            ext: item.ext,
        }
    }
}

impl From<wit::ToolUpdate> for ToolUpdate {
    fn from(update: wit::ToolUpdate) -> Self {
        Self::new(update.call_id, update.progress.into())
    }
}

impl From<ToolUpdate> for wit::ToolUpdate {
    fn from(update: ToolUpdate) -> Self {
        Self {
            call_id: update.call_id,
            progress: update.progress.into(),
        }
    }
}

record!(ModelInfo { id, label, ext });
record!(Blob { mime, data });
record!(Thinking { text, signature });
record!(Choice { key, label });

impl From<wit::ResultPart> for ResultPart {
    fn from(value: wit::ResultPart) -> Self {
        match value {
            wit::ResultPart::Text(text) => ResultPart::Text(text),
            wit::ResultPart::Blob(blob) => ResultPart::Blob(blob.into()),
            wit::ResultPart::Custom(custom) => ResultPart::Custom(custom.into()),
        }
    }
}

impl From<ResultPart> for wit::ResultPart {
    fn from(value: ResultPart) -> Self {
        match value {
            ResultPart::Text(text) => wit::ResultPart::Text(text),
            ResultPart::Blob(blob) => wit::ResultPart::Blob(blob.into()),
            ResultPart::Custom(custom) => wit::ResultPart::Custom(custom.into()),
        }
    }
}

impl From<wit::ToolResult> for ToolResult {
    fn from(value: wit::ToolResult) -> Self {
        Self {
            call_id: value.call_id,
            content: list(value.content),
            is_error: value.is_error,
            status: value.status,
            ext: value.ext,
        }
    }
}

impl From<ToolResult> for wit::ToolResult {
    fn from(value: ToolResult) -> Self {
        Self {
            call_id: value.call_id,
            content: list(value.content),
            is_error: value.is_error,
            status: value.status,
            ext: value.ext,
        }
    }
}

impl From<wit::Part> for Part {
    fn from(value: wit::Part) -> Self {
        match value {
            wit::Part::Text(text) => Part::Text(text),
            wit::Part::ToolCall(call) => Part::ToolCall(call.into()),
            wit::Part::ToolResult(result) => Part::ToolResult(result.into()),
            wit::Part::Blob(blob) => Part::Blob(blob.into()),
            wit::Part::Thinking(thinking) => Part::Thinking(thinking.into()),
            wit::Part::RedactedThinking(data) => Part::RedactedThinking(data),
            wit::Part::Custom(custom) => Part::Custom(custom.into()),
        }
    }
}

impl From<Part> for wit::Part {
    fn from(value: Part) -> Self {
        match value {
            Part::Text(text) => wit::Part::Text(text),
            Part::ToolCall(call) => wit::Part::ToolCall(call.into()),
            Part::ToolResult(result) => wit::Part::ToolResult(result.into()),
            Part::Blob(blob) => wit::Part::Blob(blob.into()),
            Part::Thinking(thinking) => wit::Part::Thinking(thinking.into()),
            Part::RedactedThinking(data) => wit::Part::RedactedThinking(data),
            Part::Custom(custom) => wit::Part::Custom(custom.into()),
        }
    }
}

impl From<wit::Message> for Message {
    fn from(value: wit::Message) -> Self {
        Self {
            role: value.role.into(),
            parts: list(value.parts),
        }
    }
}

impl From<Message> for wit::Message {
    fn from(value: Message) -> Self {
        Self {
            role: value.role.into(),
            parts: list(value.parts),
        }
    }
}

impl From<wit::Request> for Request {
    fn from(value: wit::Request) -> Self {
        Self {
            system: value.system,
            messages: list(value.messages),
            tools: list(value.tools),
            params: value.params,
            meta: value.meta,
        }
    }
}

impl From<Request> for wit::Request {
    fn from(value: Request) -> Self {
        Self {
            system: value.system,
            messages: list(value.messages),
            tools: list(value.tools),
            params: value.params,
            meta: value.meta,
        }
    }
}

record!(Usage {
    input_tokens,
    output_tokens,
    cache_read_tokens,
    cache_write_tokens,
    model,
    cost_usd,
    reasoning_tokens,
    ext,
});

impl From<wit::StopReason> for StopReason {
    fn from(value: wit::StopReason) -> Self {
        match value {
            wit::StopReason::EndTurn => StopReason::EndTurn,
            wit::StopReason::ToolUse => StopReason::ToolUse,
            wit::StopReason::MaxTokens => StopReason::MaxTokens,
            wit::StopReason::Refusal => StopReason::Refusal,
            wit::StopReason::Other(reason) => StopReason::Other(reason),
        }
    }
}

impl From<StopReason> for wit::StopReason {
    fn from(value: StopReason) -> Self {
        match value {
            StopReason::EndTurn => wit::StopReason::EndTurn,
            StopReason::ToolUse => wit::StopReason::ToolUse,
            StopReason::MaxTokens => wit::StopReason::MaxTokens,
            StopReason::Refusal => wit::StopReason::Refusal,
            StopReason::Other(reason) => wit::StopReason::Other(reason),
        }
    }
}

impl From<wit::ModelEvent> for ModelEvent {
    fn from(value: wit::ModelEvent) -> Self {
        match value {
            wit::ModelEvent::TextDelta(delta) => ModelEvent::TextDelta(delta),
            wit::ModelEvent::ThinkingDelta(delta) => ModelEvent::ThinkingDelta(delta),
            wit::ModelEvent::ToolCall(call) => ModelEvent::ToolCall(call.into()),
            wit::ModelEvent::Usage(usage) => ModelEvent::Usage(usage.into()),
            wit::ModelEvent::Stop(reason) => ModelEvent::Stop(reason.into()),
            wit::ModelEvent::ThinkingSignature(signature) => ModelEvent::ThinkingSignature(signature),
            wit::ModelEvent::RedactedThinking(data) => ModelEvent::RedactedThinking(data),
            wit::ModelEvent::Custom(custom) => ModelEvent::Custom(custom.into()),
            wit::ModelEvent::Error(error) => ModelEvent::Error(error),
        }
    }
}

impl From<ModelEvent> for wit::ModelEvent {
    fn from(value: ModelEvent) -> Self {
        match value {
            ModelEvent::TextDelta(delta) => wit::ModelEvent::TextDelta(delta),
            ModelEvent::ThinkingDelta(delta) => wit::ModelEvent::ThinkingDelta(delta),
            ModelEvent::ToolCall(call) => wit::ModelEvent::ToolCall(call.into()),
            ModelEvent::Usage(usage) => wit::ModelEvent::Usage(usage.into()),
            ModelEvent::Stop(reason) => wit::ModelEvent::Stop(reason.into()),
            ModelEvent::ThinkingSignature(signature) => wit::ModelEvent::ThinkingSignature(signature),
            ModelEvent::RedactedThinking(data) => wit::ModelEvent::RedactedThinking(data),
            ModelEvent::Custom(custom) => wit::ModelEvent::Custom(custom.into()),
            ModelEvent::Error(error) => wit::ModelEvent::Error(error),
        }
    }
}

impl From<wit::CheckRequest> for CheckRequest {
    fn from(value: wit::CheckRequest) -> Self {
        Self {
            call: value.call.into(),
            spec: value.spec.map(Into::into),
            origin: value.origin,
            ext: value.ext,
        }
    }
}

impl From<CheckRequest> for wit::CheckRequest {
    fn from(value: CheckRequest) -> Self {
        Self {
            call: value.call.into(),
            spec: value.spec.map(Into::into),
            origin: value.origin,
            ext: value.ext,
        }
    }
}

impl From<wit::Decision> for Decision {
    fn from(value: wit::Decision) -> Self {
        match value {
            wit::Decision::Allow(call) => Decision::Allow(call.into()),
            wit::Decision::Deny(reason) => Decision::Deny(reason),
        }
    }
}

impl From<Decision> for wit::Decision {
    fn from(value: Decision) -> Self {
        match value {
            Decision::Allow(call) => wit::Decision::Allow(call.into()),
            Decision::Deny(reason) => wit::Decision::Deny(reason),
        }
    }
}

impl From<wit::Question> for Question {
    fn from(value: wit::Question) -> Self {
        Self {
            text: value.text,
            choices: list(value.choices),
            default_key: value.default_key,
            source: value.source,
            ext: value.ext,
        }
    }
}

impl From<Question> for wit::Question {
    fn from(value: Question) -> Self {
        Self {
            text: value.text,
            choices: list(value.choices),
            default_key: value.default_key,
            source: value.source,
            ext: value.ext,
        }
    }
}

impl From<wit::ToolRun> for ToolRun {
    fn from(value: wit::ToolRun) -> Self {
        Self {
            call: value.call.into(),
            result: value.result.into(),
            duration_ms: value.duration_ms,
        }
    }
}

impl From<ToolRun> for wit::ToolRun {
    fn from(value: ToolRun) -> Self {
        Self {
            call: value.call.into(),
            result: value.result.into(),
            duration_ms: value.duration_ms,
        }
    }
}

impl From<wit::ToolRefusal> for ToolRefusal {
    fn from(value: wit::ToolRefusal) -> Self {
        Self {
            call: value.call.into(),
            reason: value.reason,
        }
    }
}

impl From<ToolRefusal> for wit::ToolRefusal {
    fn from(value: ToolRefusal) -> Self {
        Self {
            call: value.call.into(),
            reason: value.reason,
        }
    }
}

impl From<wit::ToolActivity> for ToolActivity {
    fn from(value: wit::ToolActivity) -> Self {
        match value {
            wit::ToolActivity::Started(call) => ToolActivity::Started(call.into()),
            wit::ToolActivity::Progress(update) => ToolActivity::Progress(update.into()),
            wit::ToolActivity::Finished(run) => ToolActivity::Finished(run.into()),
            wit::ToolActivity::Refused(refusal) => ToolActivity::Refused(refusal.into()),
        }
    }
}

impl From<ToolActivity> for wit::ToolActivity {
    fn from(value: ToolActivity) -> Self {
        match value {
            ToolActivity::Started(call) => wit::ToolActivity::Started(call.into()),
            ToolActivity::Progress(update) => wit::ToolActivity::Progress(update.into()),
            ToolActivity::Finished(run) => wit::ToolActivity::Finished(run.into()),
            ToolActivity::Refused(refusal) => wit::ToolActivity::Refused(refusal.into()),
        }
    }
}

impl From<wit::Event> for Event {
    fn from(value: wit::Event) -> Self {
        match value {
            wit::Event::SessionStart => Event::SessionStart,
            wit::Event::SessionEnd => Event::SessionEnd,
            wit::Event::TurnStart => Event::TurnStart,
            wit::Event::TurnEnd => Event::TurnEnd,
            wit::Event::Tool(activity) => Event::Tool(activity.into()),
            wit::Event::Error(error) => Event::Error(error),
            wit::Event::Custom(custom) => Event::Custom(custom.into()),
        }
    }
}

impl From<Event> for wit::Event {
    fn from(value: Event) -> Self {
        match value {
            Event::SessionStart => wit::Event::SessionStart,
            Event::SessionEnd => wit::Event::SessionEnd,
            Event::TurnStart => wit::Event::TurnStart,
            Event::TurnEnd => wit::Event::TurnEnd,
            Event::Tool(activity) => wit::Event::Tool(activity.into()),
            Event::Error(error) => wit::Event::Error(error),
            Event::Custom(custom) => wit::Event::Custom(custom.into()),
        }
    }
}

impl From<crate::commands::CommandSpec> for wit::CommandSpec {
    fn from(value: crate::commands::CommandSpec) -> Self {
        Self {
            name: value.name,
            summary: value.summary,
            args_hint: value.args_hint,
            ext: value.ext,
        }
    }
}

impl From<crate::commands::Outcome> for wit::Outcome {
    fn from(value: crate::commands::Outcome) -> Self {
        use crate::commands::Outcome;
        match value {
            Outcome::Done(text) => wit::Outcome::Done(text),
            Outcome::Submit(message) => wit::Outcome::Submit(message.into()),
            Outcome::Choose(choice) => wit::Outcome::Choose(wit::CommandChoice {
                question: choice.question.into(),
                command: choice.command,
            }),
            Outcome::Exit => wit::Outcome::Exit,
        }
    }
}

impl From<wit::Outcome> for crate::commands::Outcome {
    fn from(value: wit::Outcome) -> Self {
        use crate::commands::{CommandChoice, Outcome};
        match value {
            wit::Outcome::Done(text) => Outcome::Done(text),
            wit::Outcome::Submit(message) => Outcome::Submit(message.into()),
            wit::Outcome::Choose(choice) => Outcome::Choose(CommandChoice::new(choice.question.into(), choice.command)),
            wit::Outcome::Exit => Outcome::Exit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message with every kind of part survives the trip through the
    /// bindings unchanged.
    #[test]
    fn messages_round_trip() {
        let result = ToolResult::new(
            "1",
            vec![
                ResultPart::Text("a".into()),
                ResultPart::Blob(Blob::new("image/png", vec![1, 2])),
                ResultPart::Custom(Custom::new("x.y", "{}")),
            ],
        )
        .with_status("exit 1")
        .with_ext("mcp.annotations", "{}");
        let message = Message::new(
            Role::Assistant,
            vec![
                Part::Text("hi".into()),
                Part::ToolCall(ToolCall::new("1", "t", "{}")),
                Part::ToolResult(result),
                Part::Blob(Blob::new("image/png", vec![3])),
                Part::Thinking(Thinking::new("hmm").with_signature("sig")),
                Part::RedactedThinking("xyz".into()),
                Part::Custom(Custom::new("a.b", "1")),
            ],
        );
        let back = Message::from(wit::Message::from(message.clone()));
        assert_eq!(back, message);
    }

    #[test]
    fn progress_round_trips_through_output_events() {
        let item = ToolProgress {
            output: vec![
                ToolOutput::new(OutputStream::Stdout, "out"),
                ToolOutput::new(OutputStream::Stderr, "err"),
            ],
            status: Some("running".into()),
            done: Some(0.75),
            deadline: Some(Deadline::new(10, 40)),
            ext: vec![("test.ext".into(), "true".into())],
        };
        let event = Event::Tool(ToolActivity::Progress(ToolUpdate::new("c", item)));
        assert_eq!(Event::from(wit::Event::from(event.clone())), event);
    }

    #[test]
    fn events_round_trip() {
        let events = [
            ModelEvent::Usage(Usage::new(1, 2).with_reasoning_tokens(1).with_model("m")),
            ModelEvent::Stop(StopReason::Other("pause".into())),
            ModelEvent::Error(crate::Error::Unavailable("busy".into())),
        ];
        for event in events {
            assert_eq!(ModelEvent::from(wit::ModelEvent::from(event.clone())), event);
        }
        let event = Event::Tool(ToolActivity::Refused(ToolRefusal::new(
            ToolCall::new("1", "t", "{}"),
            "no",
        )));
        assert_eq!(Event::from(wit::Event::from(event.clone())), event);
    }
}
