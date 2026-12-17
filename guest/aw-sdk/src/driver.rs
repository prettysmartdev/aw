//! Driver hooks: the agent loop itself.

mod tool;
pub use tool::{ToolOutcome, run_tool};

use std::mem;

use futures::{FutureExt, pin_mut, select_biased};

use crate::{Events, Message, ModelEvent, Part, Result, Role, StopReason, Thinking, ToolCall, Usage, output};

/// The agent loop. Exactly one driver runs per session; it calls the other
/// hooks through [`crate::input`], [`crate::context`], [`crate::model`],
/// [`mod@crate::tools`] and [`crate::output`]. It does not call the gates: the
/// host asks them about every [`crate::tools::call`], and a call they deny
/// fails with [`Error::Denied`](crate::Error::Denied).
///
/// A driver can call [`crate::turn::step`] between tool steps to let the
/// host apply eligible manifest changes before the next completion.
///
/// ```
/// use aw::prelude::*;
///
/// /// Answers one message and ends.
/// #[derive(serde::Deserialize)]
/// struct Once;
///
/// #[aw::hook]
/// impl Driver for Once {
///     async fn run(&self) -> aw::Result<()> {
///         if let Some(message) = aw::input::next().await? {
///             let events = aw::model::complete(Request::new(vec![message])).await;
///             let completion = aw::driver::render(events).await?;
///             aw::Conversation::append(&completion.message)?;
///         }
///         Ok(())
///     }
/// }
/// ```
pub trait Driver {
    /// Runs the session to completion.
    async fn run(&self) -> Result<()>;
}

/// What a completion made: the assistant message, with the tool calls the
/// model asked for, and how it ended.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Completion {
    /// The assistant message, in the order its parts arrived. Empty when the
    /// completion produced nothing to keep.
    pub message: Message,
    /// The tool calls in the message, in order.
    pub calls: Vec<ToolCall>,
    /// Why the model stopped, when it said so.
    pub stop: Option<StopReason>,
    /// What the completion used, when the model reported it.
    pub usage: Option<Usage>,
    /// Whether the user interrupted the turn. The message then holds what
    /// arrived, with no tool calls, since they must not run.
    pub interrupted: bool,
}

/// Shows `events` with the output stack while assembling the message they
/// make, and stops early, keeping what arrived, when the user interrupts
/// the turn.
///
/// The output stack sees every event, the completion's error included, so a
/// driver does not show a failed completion again. Fails with the
/// completion's error, or else with the output stack's.
pub async fn render(events: Events) -> Result<Completion> {
    let (sender, shown) = Events::channel();
    let (assembled, shown) = futures::join!(assemble(events, sender), output::render(shown));
    let completion = assembled?;
    shown?;
    Ok(completion)
}

/// Reads `events` into a [`Completion`], sending each to the output stack.
/// Stops at an interrupt, dropping `sender` so the output's stream ends
/// without a stop event.
async fn assemble(mut events: Events, mut sender: crate::EventSender) -> Result<Completion> {
    let mut message = Assembler::default();
    let interrupted = crate::terminal::interrupted().fuse();
    pin_mut!(interrupted);
    loop {
        let next = events.next().fuse();
        pin_mut!(next);
        let event = select_biased! {
            () = interrupted => return Ok(message.interrupted()),
            event = next => event,
        };
        let Some(event) = event else {
            return Ok(message.finish());
        };
        // An output stack that stopped reading still lets the turn go on.
        let _ = sender.send(event.clone()).await;
        message.push(event)?;
    }
}

/// Assembles the assistant message from a completion's events, in the order
/// they arrived. [`render`] uses it; a hook that reads a completion without
/// showing it can too.
///
/// ```
/// use aw::driver::Assembler;
/// use aw::{ModelEvent, StopReason};
///
/// let mut message = Assembler::default();
/// message.push(ModelEvent::TextDelta("Hi".into())).unwrap();
/// message.push(ModelEvent::Stop(StopReason::EndTurn)).unwrap();
/// assert_eq!(message.finish().message.text(), "Hi");
/// ```
#[derive(Debug, Default)]
pub struct Assembler {
    parts: Vec<Part>,
    text: String,
    thinking: String,
    calls: Vec<ToolCall>,
    stop: Option<StopReason>,
    usage: Option<Usage>,
}

impl Assembler {
    /// Adds `event` to the message. A [`ModelEvent::Error`] is returned as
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
            ModelEvent::Usage(usage) => self.usage = Some(usage),
            ModelEvent::Stop(reason) => self.stop = Some(reason),
            ModelEvent::Error(error) => return Err(error),
        }
        Ok(())
    }

    /// The text so far that has not been followed by a tool call or thinking.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The completion as it ended.
    pub fn finish(mut self) -> Completion {
        self.flush_thinking(None);
        self.flush_text();
        Completion {
            message: Message::new(Role::Assistant, self.parts),
            calls: self.calls,
            stop: self.stop,
            usage: self.usage,
            interrupted: false,
        }
    }

    /// The completion as it was when the user interrupted it: what arrived,
    /// with no tool calls, since they must not run.
    pub fn interrupted(self) -> Completion {
        let mut completion = self.finish();
        completion
            .message
            .parts
            .retain(|part| !matches!(part, Part::ToolCall(_)));
        completion.calls.clear();
        completion.interrupted = true;
        completion
    }

    fn flush_text(&mut self) {
        if !self.text.is_empty() {
            self.parts.push(Part::Text(mem::take(&mut self.text)));
        }
    }

    fn flush_thinking(&mut self, signature: Option<String>) {
        if !self.thinking.is_empty() || signature.is_some() {
            let mut thinking = Thinking::new(mem::take(&mut self.thinking));
            thinking.signature = signature;
            self.parts.push(Part::Thinking(thinking));
        }
    }
}

#[doc(hidden)]
pub mod export {
    use super::Driver;
    use crate::{Init, Result};

    pub async fn run<H: Driver + Init + 'static>() -> Result<()> {
        crate::init::instance::<H>()?.run().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    fn call() -> ToolCall {
        ToolCall::new("1", "read_file", "{}")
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
            ModelEvent::Usage(Usage::new(3, 4)),
            ModelEvent::Stop(StopReason::ToolUse),
        ] {
            message.push(event).unwrap();
        }
        let completion = message.finish();
        assert_eq!(
            completion.message.parts,
            vec![
                Part::Thinking(Thinking::new("hmm").with_signature("sig")),
                Part::Text("Let me look.".into()),
                Part::ToolCall(call()),
            ]
        );
        assert_eq!(completion.calls, vec![call()]);
        assert_eq!(completion.stop, Some(StopReason::ToolUse));
        assert_eq!(completion.usage, Some(Usage::new(3, 4)));
        assert!(!completion.interrupted);
    }

    #[test]
    fn interrupted_messages_drop_their_calls() {
        let mut message = Assembler::default();
        message.push(ModelEvent::TextDelta("Partial".into())).unwrap();
        message.push(ModelEvent::ToolCall(call())).unwrap();
        let completion = message.interrupted();
        assert_eq!(completion.message.parts, vec![Part::Text("Partial".into())]);
        assert!(completion.calls.is_empty());
        assert!(completion.interrupted);
    }

    #[test]
    fn errors_fail_the_message() {
        let mut message = Assembler::default();
        let error = Error::Unavailable("overloaded".into());
        assert_eq!(message.push(ModelEvent::Error(error.clone())), Err(error));
    }
}
