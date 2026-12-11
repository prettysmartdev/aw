//! Output hooks: showing the session to the user.

use std::mem;

use crate::bindings::aw::hooks::output as host;
use crate::{Events, Message, ModelEvent, Next, Part, Rendered, Result, Role, Thinking, ToolActivity, ToolCall};

/// Shows the session: completions as they stream, and tool calls.
///
/// ```
/// use aw::prelude::*;
///
/// /// Shows nothing; only assembles the message.
/// #[derive(serde::Deserialize)]
/// struct Silent;
///
/// #[aw::hook]
/// impl Output for Silent {
///     async fn render(&self, mut events: Events) -> aw::Result<Rendered> {
///         let mut message = aw::output::Assembler::default();
///         while let Some(event) = events.next().await {
///             message.push(event)?;
///         }
///         Ok(message.finish())
///     }
/// }
/// ```
pub trait Output {
    /// Renders a completion as it streams and returns the message it
    /// assembled, with the tool calls in it.
    async fn render(&self, events: Events, next: &Next<Self>) -> Result<Rendered>;

    /// Shows what happened to a tool call. By default, passes it down.
    async fn show_tool(&self, activity: ToolActivity, next: &Next<Self>) -> Result<()> {
        next.show_tool(activity).await
    }
}

/// Renders `events` with the output stack.
pub async fn render(events: Events) -> Result<Rendered> {
    host::render(events.into_reader(crate::bindings::wit_stream::new::<ModelEvent>)).await
}

/// Shows tool activity with the output stack.
pub async fn show_tool(activity: ToolActivity) -> Result<()> {
    host::show_tool(activity).await
}

impl<H: Output + ?Sized> Next<H> {
    /// Lets the next output hook render `events`.
    pub async fn render(&self, events: Events) -> Result<Rendered> {
        render(events).await
    }

    /// Lets the next output hook show `activity`.
    pub async fn show_tool(&self, activity: ToolActivity) -> Result<()> {
        show_tool(activity).await
    }
}

/// Assembles the assistant message from a completion's events, in the order
/// they arrived.
#[derive(Debug, Default)]
pub struct Assembler {
    parts: Vec<Part>,
    text: String,
    thinking: String,
    calls: Vec<ToolCall>,
}

impl Assembler {
    /// Adds `event` to the message. An [`ModelEvent::Error`] is returned as
    /// the error, since the completion failed.
    pub fn push(&mut self, event: ModelEvent) -> Result<()> {
        match event {
            ModelEvent::TextDelta(delta) => {
                self.flush_thinking(None);
                self.text.push_str(&delta);
            }
            ModelEvent::ThinkingDelta(delta) => {
                self.flush_text();
                self.thinking.push_str(&delta);
            }
            ModelEvent::ThinkingSignature(signature) => self.flush_thinking(Some(signature)),
            ModelEvent::ToolCall(call) => {
                self.flush_thinking(None);
                self.flush_text();
                self.parts.push(Part::ToolCall(call.clone()));
                self.calls.push(call);
            }
            ModelEvent::RedactedThinking(data) => {
                self.flush_thinking(None);
                self.flush_text();
                self.parts.push(Part::RedactedThinking(data));
            }
            ModelEvent::Custom(custom) => {
                self.flush_thinking(None);
                self.flush_text();
                self.parts.push(Part::Custom(custom));
            }
            ModelEvent::Error(error) => return Err(error),
            ModelEvent::Usage(_) | ModelEvent::Stop(_) => {}
        }
        Ok(())
    }

    /// The text so far that has not been followed by a tool call or thinking.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The message and its tool calls.
    pub fn finish(mut self) -> Rendered {
        self.flush_thinking(None);
        self.flush_text();
        Rendered {
            message: Message {
                role: Role::Assistant,
                parts: self.parts,
            },
            calls: self.calls,
        }
    }

    /// What the message was when the user interrupted it: what arrived, with
    /// no tool calls, since they must not run.
    pub fn interrupted(self) -> Rendered {
        let mut rendered = self.finish();
        rendered.message.parts.retain(|part| !matches!(part, Part::ToolCall(_)));
        rendered.calls.clear();
        rendered
    }

    fn flush_text(&mut self) {
        if !self.text.is_empty() {
            self.parts.push(Part::Text(mem::take(&mut self.text)));
        }
    }

    fn flush_thinking(&mut self, signature: Option<String>) {
        if !self.thinking.is_empty() || signature.is_some() {
            self.parts.push(Part::Thinking(Thinking {
                text: mem::take(&mut self.thinking),
                signature,
            }));
        }
    }
}

#[doc(hidden)]
pub mod export {
    use wit_bindgen::StreamReader;

    use super::Output;
    use crate::{Events, Init, ModelEvent, Next, Rendered, Result, ToolActivity};

    pub async fn render<H: Output + Init + 'static>(events: StreamReader<ModelEvent>) -> Result<Rendered> {
        crate::init::instance::<H>()?
            .render(Events::from_reader(events), &Next::new())
            .await
    }

    pub async fn show_tool<H: Output + Init + 'static>(activity: ToolActivity) -> Result<()> {
        crate::init::instance::<H>()?.show_tool(activity, &Next::new()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, StopReason};

    fn call() -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        }
    }

    #[test]
    fn parts_keep_their_order() {
        let mut message = Assembler::default();
        for event in [
            ModelEvent::ThinkingDelta("hmm".into()),
            ModelEvent::ThinkingSignature("sig".into()),
            ModelEvent::TextDelta("Let me ".into()),
            ModelEvent::TextDelta("look.".into()),
            ModelEvent::ToolCall(call()),
            ModelEvent::Stop(StopReason::ToolUse),
        ] {
            message.push(event).unwrap();
        }
        let rendered = message.finish();
        assert_eq!(
            rendered.message.parts,
            vec![
                Part::Thinking(Thinking {
                    text: "hmm".into(),
                    signature: Some("sig".into())
                }),
                Part::Text("Let me look.".into()),
                Part::ToolCall(call()),
            ]
        );
        assert_eq!(rendered.calls, vec![call()]);
    }

    #[test]
    fn interrupted_messages_drop_their_calls() {
        let mut message = Assembler::default();
        message.push(ModelEvent::TextDelta("Partial".into())).unwrap();
        message.push(ModelEvent::ToolCall(call())).unwrap();
        let rendered = message.interrupted();
        assert_eq!(rendered.message.parts, vec![Part::Text("Partial".into())]);
        assert!(rendered.calls.is_empty());
    }

    #[test]
    fn errors_fail_the_message() {
        let mut message = Assembler::default();
        let error = Error::Unavailable("overloaded".into());
        assert_eq!(message.push(ModelEvent::Error(error.clone())), Err(error));
    }
}
