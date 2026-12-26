//! Driver hooks: the agent loop itself.

mod tool;
pub use tool::{ToolOutcome, run_tool};

use std::mem;

use futures::{FutureExt, pin_mut, select_biased};

use crate::{
    Conversation, Events, Message, ModelEvent, Part, Result, Role, StopReason, Thinking, ToolCall, ToolResult, Usage,
    output,
};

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
    /// Whether the completion was cut short: the user interrupted the turn,
    /// or the model's events ended without a [`ModelEvent::Stop`]. The
    /// message then holds what arrived, with no tool calls, since they must
    /// not run.
    pub interrupted: bool,
    /// Whether it was the model that cut the completion short: its events
    /// ended without a [`ModelEvent::Stop`], and the user did not interrupt
    /// the turn. [`interrupted`](Completion::interrupted) is then set too. A
    /// driver ends the turn as failed, without showing the failure: the
    /// output stack saw the stream end.
    pub ended_early: bool,
}

/// Shows `events` with the output stack while assembling the message they
/// make, and stops early, keeping what arrived, when the user interrupts
/// the turn. Events that end without a [`ModelEvent::Stop`] were cut short,
/// and make the same [interrupted](Completion::interrupted) completion, with
/// [`ended_early`](Completion::ended_early) set.
///
/// The output stack sees every event, the completion's error included, so a
/// driver does not show a failed completion again. Fails with the
/// completion's error, or else with the output stack's.
pub async fn render(events: Events) -> Result<Completion> {
    let (sender, shown) = Events::channel();
    let (assembled, shown) = futures::join!(
        assemble(events, sender, crate::terminal::interrupted()),
        output::render(shown)
    );
    let completion = assembled?;
    shown?;
    Ok(completion)
}

/// Reads `events` into a [`Completion`], sending each to the output stack.
/// Stops once `interrupted` completes, dropping `sender` so the output's stream ends
/// without a stop event.
async fn assemble(
    mut events: Events,
    mut sender: crate::EventSender,
    interrupted: impl Future<Output = ()>,
) -> Result<Completion> {
    let mut message = Assembler::default();
    let interrupted = interrupted.fuse();
    pin_mut!(interrupted);
    loop {
        let next = events.next().fuse();
        pin_mut!(next);
        let event = select_biased! {
            () = interrupted => return Ok(message.interrupted()),
            event = next => event,
        };
        let Some(event) = event else {
            return Ok(message.ended());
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
            ended_early: false,
        }
    }

    /// The completion once its events have ended: as it ended if the model
    /// said it stopped, and otherwise cut short.
    fn ended(self) -> Completion {
        if self.stop.is_some() {
            self.finish()
        } else {
            let mut completion = self.interrupted();
            completion.ended_early = true;
            completion
        }
    }

    /// The completion as it was when it was cut short, by the user or because
    /// its events ended without a stop: what arrived, with no tool calls,
    /// since they must not run.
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

/// What a tool call is answered with when its session ended before it did.
/// The driver cannot tell a call that never started from one that was cut
/// off, so the text does not say that the call did not run.
const UNFINISHED: &str =
    "the session ended before this call finished. It may have taken effect. Check before you try it again.";

/// Answers the tool calls at the end of the conversation that have no
/// result, as an aw that was killed during a turn leaves them, each with the
/// error `the session ended before this call finished. It may have taken
/// effect. Check before you try it again.` Model providers refuse a
/// conversation in which a tool call has no result.
///
/// A driver calls it once, before it waits for its first input, so that a
/// session resumed with `aw --resume` can go on. It runs no tool and sends
/// nothing to the model; when every call has its result, as in a new
/// session, it changes nothing.
///
/// ```no_run
/// # async fn demo() -> aw::Result<()> {
/// aw::driver::close_dangling_calls()?;
/// while let Some(message) = aw::input::next().await? {
///     aw::Conversation::append(&message)?;
///     // …
/// }
/// # Ok(())
/// # }
/// ```
pub fn close_dangling_calls() -> Result<()> {
    let results = dangling(Conversation::load().messages());
    if results.is_empty() {
        return Ok(());
    }
    Conversation::append(&Message::tool_results(results))
}

/// A result for each call of the last assistant message that has none,
/// when nothing but tool results follows that message.
fn dangling(messages: &[Message]) -> Vec<ToolResult> {
    let answers = messages
        .iter()
        .rev()
        .take_while(|message| message.role == Role::Tool)
        .count();
    let (before, answers) = messages.split_at(messages.len() - answers);
    let Some(asked) = before.last().filter(|message| message.role == Role::Assistant) else {
        return Vec::new();
    };
    let answered: Vec<&str> = answers
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            Part::ToolResult(result) => Some(result.call_id.as_str()),
            _ => None,
        })
        .collect();
    asked
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::ToolCall(call) if !answered.contains(&call.id.as_str()) => {
                Some(ToolResult::error(&call.id, UNFINISHED))
            }
            _ => None,
        })
        .collect()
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
        assert!(!completion.interrupted && !completion.ended_early);
    }

    #[test]
    fn interrupted_messages_drop_their_calls() {
        let mut message = Assembler::default();
        message.push(ModelEvent::TextDelta("Partial".into())).unwrap();
        message.push(ModelEvent::ToolCall(call())).unwrap();
        let completion = message.interrupted();
        assert_eq!(completion.message.parts, vec![Part::Text("Partial".into())]);
        assert!(completion.calls.is_empty());
        assert!(completion.interrupted && !completion.ended_early);
    }

    #[test]
    fn an_interrupt_before_the_events_end_is_the_users() {
        let (sender, _shown) = Events::channel();
        let events = Events::new([ModelEvent::TextDelta("Partial".into())]);
        let completion = futures::executor::block_on(assemble(events, sender, std::future::ready(()))).unwrap();
        assert!(completion.interrupted && !completion.ended_early);
    }

    /// What [`assemble`] makes of `events`, and the events it passed on.
    fn assembled(events: impl IntoIterator<Item = ModelEvent>) -> (Result<Completion>, Vec<ModelEvent>) {
        futures::executor::block_on(async {
            let (sender, mut shown) = Events::channel();
            let shown = async {
                let mut events = Vec::new();
                while let Some(event) = shown.next().await {
                    events.push(event);
                }
                events
            };
            futures::join!(assemble(Events::new(events), sender, std::future::pending()), shown)
        })
    }

    #[test]
    fn a_stream_that_stops_makes_a_whole_completion() {
        let events = [
            ModelEvent::TextDelta("Let me look.".into()),
            ModelEvent::ToolCall(call()),
            ModelEvent::Stop(StopReason::ToolUse),
        ];
        let (completion, shown) = assembled(events.clone());
        let completion = completion.unwrap();
        assert_eq!(completion.calls, [call()]);
        assert_eq!(
            completion.message.parts,
            [Part::Text("Let me look.".into()), Part::ToolCall(call())]
        );
        assert_eq!(completion.stop, Some(StopReason::ToolUse));
        assert!(!completion.interrupted);
        assert_eq!(shown, events);
    }

    #[test]
    fn a_stream_that_ends_without_a_stop_is_cut_short_and_loses_its_calls() {
        let events = [
            ModelEvent::TextDelta("Let me look.".into()),
            ModelEvent::ToolCall(call()),
            ModelEvent::Usage(Usage::new(3, 4)),
        ];
        let (completion, shown) = assembled(events.clone());
        let completion = completion.unwrap();
        assert!(completion.calls.is_empty());
        assert_eq!(completion.message.parts, [Part::Text("Let me look.".into())]);
        assert_eq!(completion.stop, None);
        assert_eq!(completion.usage, Some(Usage::new(3, 4)));
        assert!(completion.interrupted && completion.ended_early);
        // The output stack sees the same stream, which has no stop either.
        assert_eq!(shown, events);
    }

    #[test]
    fn a_stream_that_fails_is_its_error() {
        let error = Error::Unavailable("overloaded".into());
        let (completion, _) = assembled([ModelEvent::ToolCall(call()), ModelEvent::Error(error.clone())]);
        assert_eq!(completion, Err(error));
    }

    fn asked(ids: &[&str]) -> Message {
        let calls = ids.iter().map(|id| Part::ToolCall(ToolCall::new(*id, "shell", "{}")));
        Message::new(Role::Assistant, calls.collect::<Vec<_>>())
    }

    fn answered(ids: &[&str]) -> Message {
        Message::tool_results(ids.iter().map(|id| ToolResult::ok(*id, "done")).collect::<Vec<_>>())
    }

    #[test]
    fn calls_the_session_ended_before_are_dangling() {
        let ids = |messages: &[Message]| -> Vec<String> {
            dangling(messages).into_iter().map(|result| result.call_id).collect()
        };
        let user = Message::user("go");
        assert_eq!(ids(&[user.clone(), asked(&["a", "b"])]), ["a", "b"]);
        assert_eq!(ids(&[asked(&["a", "b", "c"]), answered(&["b"])]), ["a", "c"]);
        assert_eq!(ids(&[asked(&["a", "b"]), answered(&["a"]), answered(&["b"])]), [""; 0]);
        for settled in [
            vec![],
            vec![user.clone()],
            vec![asked(&["a"]), answered(&["a"]), user.clone()],
            vec![answered(&["a"])],
            // Not at the end: a result could no longer follow its call.
            vec![asked(&["a"]), user],
        ] {
            assert_eq!(dangling(&settled), [], "{settled:?}");
        }
        let result = dangling(&[asked(&["a"])]).remove(0);
        assert!(result.is_error);
        assert_eq!(
            result.text(),
            "the session ended before this call finished. It may have taken effect. Check before you try it again."
        );
    }

    #[test]
    fn errors_fail_the_message() {
        let mut message = Assembler::default();
        let error = Error::Unavailable("overloaded".into());
        assert_eq!(message.push(ModelEvent::Error(error.clone())), Err(error));
    }
}
