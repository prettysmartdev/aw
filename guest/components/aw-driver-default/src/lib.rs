//! The default driver: reads a user message, completes it with the model and
//! runs the tool calls the model asks for until it answers without any, then
//! waits for the next message.
//!
//! A tool call goes to the tools stack, which the host sends through the
//! gates first: the driver never asks the gates itself. A call the gates
//! deny, or to a tool this driver did not offer, goes back to the model as a
//! refused result and the loop goes on. A failed turn ends; in a one-shot run
//! it ends the run with the error.
//!
//! The output stack sees each completion as it streams and hears
//! `session-start`, `turn-start` and `turn-end` around each turn, each tool
//! call's activity, `error` for a failure that ended a turn other than the
//! completion's own (which it saw in the stream), and `session-end`, also
//! when the session ends with an error.
//!
//! `queued = "between-steps"` (the default) takes waiting user messages
//! after tool results, before the next completion. `queued = "next-turn"`
//! leaves them for later turns. Slash commands always wait for a later turn.
//!
//! Independently, `reload = "next-step"` (the default) lets the host apply
//! eligible manifest changes after tool results and any waiting messages,
//! before the next completion. `reload = "next-turn"` leaves all reloads
//! for the turn boundary. The driver reads both settings once per turn.

use std::ops::ControlFlow;
use std::time::Instant;

use aw::prelude::*;
use aw::{Conversation, ToolRefusal, ToolRun, context, driver, input, model, output, terminal, tools};
use serde::Deserialize;

/// The driver's config.
#[derive(Debug, Deserialize, aw::Config, aw::Settings)]
#[serde(deny_unknown_fields)]
struct Loop {
    /// The most completions in one turn, so a model that keeps calling tools
    /// cannot run forever.
    #[serde(default = "default_max_steps")]
    #[config(default = 100)]
    max_steps: u32,
    /// When queued messages enter the conversation: between tool steps or in the next turn.
    #[serde(default)]
    #[config(one_of = ["between-steps", "next-turn"], default = "between-steps")]
    #[setting(runtime, command, one_of = ["between-steps", "next-turn"], default = "between-steps")]
    queued: Queued,
    /// Allow eligible manifest changes between tool steps or wait for the next turn.
    #[serde(default)]
    #[config(one_of = ["next-step", "next-turn"], default = "next-step")]
    #[setting(runtime, one_of = ["next-step", "next-turn"], default = "next-step")]
    reload: Reload,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Reload {
    #[default]
    NextStep,
    NextTurn,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Queued {
    #[default]
    BetweenSteps,
    NextTurn,
}

impl Queued {
    /// Records a tool step before taking any more user messages. Passing
    /// the operations in keeps this ordering testable without a host.
    async fn finish_step<F: std::future::Future<Output = aw::Result<Vec<Message>>>>(
        self,
        results: Vec<ToolResult>,
        mut append: impl FnMut(&Message) -> aw::Result<()>,
        take_waiting: impl FnOnce() -> F,
    ) -> aw::Result<()> {
        append(&Message::tool_results(results))?;
        if self == Self::BetweenSteps {
            for message in take_waiting().await? {
                append(&message)?;
            }
        }
        Ok(())
    }
}

fn default_max_steps() -> u32 {
    100
}

/// Why a turn or the session failed, and whether the output stack has seen
/// it.
struct Failure {
    error: aw::Error,
    shown: bool,
}

impl Failure {
    /// A failure the output stack has not seen.
    fn new(error: aw::Error) -> Self {
        Self { error, shown: false }
    }

    /// Tells the output stack about the failure unless it has seen it.
    async fn show(mut self) -> Self {
        if !self.shown {
            // The failure itself is the one to report.
            let _ = output::notify(Event::Error(self.error.clone())).await;
            self.shown = true;
        }
        self
    }
}

impl From<aw::Error> for Failure {
    fn from(error: aw::Error) -> Self {
        Self::new(error)
    }
}

#[aw::hook]
impl Driver for Loop {
    async fn run(&self) -> aw::Result<()> {
        output::notify(Event::SessionStart).await?;
        let session = match self.turns().await {
            Ok(()) => Ok(()),
            Err(failure) => Err(failure.show().await.error),
        };
        let ended = output::notify(Event::SessionEnd).await;
        session.and(ended)
    }
}

impl Loop {
    /// Runs turns until the input ends. In a live session (a chat, or stdio
    /// mode) a failed turn is shown and the session goes on; otherwise it
    /// ends the session.
    async fn turns(&self) -> Result<(), Failure> {
        while let Some(message) = input::next().await? {
            // The driver instance lives for the session. Read its runtime
            // settings at the input boundary and keep them for the whole turn.
            let Self { queued, reload, .. } = aw::config::<Self>()?;
            Conversation::append(&message)?;
            output::notify(Event::TurnStart).await?;
            let turn = match self.turn(queued, reload).await {
                Ok(()) => None,
                Err(failure) => Some(failure.show().await),
            };
            output::notify(Event::TurnEnd).await?;
            if let Some(failure) = turn
                && !terminal::info().live
            {
                return Err(failure);
            }
        }
        Ok(())
    }

    /// Completes and runs tools until the model answers without tool calls.
    async fn turn(&self, queued: Queued, reload: Reload) -> Result<(), Failure> {
        for _ in 0..self.max_steps {
            let req = request().await?;
            let completion = driver::render(complete(req.clone())).await.map_err(|error| Failure {
                // The output stack saw the completion fail in its stream.
                error,
                shown: true,
            })?;
            if !completion.message.is_empty() {
                Conversation::append(&completion.message)?;
            }
            let mut results = Vec::with_capacity(completion.calls.len());
            for call in completion.calls {
                results.push(run_tool(call, &req).await?);
            }
            let flow = finish_completion(
                results,
                queued,
                reload,
                Conversation::append,
                input::take_waiting,
                aw::turn::step,
            )
            .await?;
            if flow.is_break() {
                return Ok(());
            }
        }
        Err(Failure::new(aw::Error::Backend(format!(
            "the model called tools {} times in one turn, so the turn was stopped; raise `max_steps` in the driver's config to allow more",
            self.max_steps
        ))))
    }
}

/// Each tool call produces one result, including refusals. A completion
/// without calls ends the turn without offering a step boundary.
async fn finish_completion<W, S>(
    results: Vec<ToolResult>,
    queued: Queued,
    reload: Reload,
    append: impl FnMut(&Message) -> aw::Result<()>,
    take_waiting: impl FnOnce() -> W,
    step: impl FnOnce() -> S,
) -> aw::Result<ControlFlow<()>>
where
    W: Future<Output = aw::Result<Vec<Message>>>,
    S: Future<Output = aw::Result<aw::turn::StepOutcome>>,
{
    if results.is_empty() {
        return Ok(ControlFlow::Break(()));
    }
    queued.finish_step(results, append, take_waiting).await?;
    if reload == Reload::NextStep {
        // request() lists tools again regardless of the outcome.
        step().await?;
    }
    Ok(ControlFlow::Continue(()))
}

/// The request for the next completion: the conversation and the tools on
/// offer, as the context stack prepares it.
async fn request() -> aw::Result<Request> {
    let tools = tools::list().await?;
    context::prepare(Request::new(Conversation::load().into_messages()).with_tools(tools)).await
}

/// The model's events for `req`, starting at once so the output hook shows
/// progress while the model hook connects.
fn complete(req: Request) -> Events {
    let (mut sender, events) = Events::channel();
    aw::spawn(async move {
        let mut stream = model::complete(req).await;
        while let Some(event) = stream.next().await {
            if sender.send(event).await.is_err() {
                return;
            }
        }
    });
    events
}

/// Runs `call` if it was offered, and returns what the model is told. The
/// host consults the gates on `tools::call`; a call they deny comes back as
/// `denied` and is reported as refused.
async fn run_tool(call: ToolCall, req: &Request) -> aw::Result<ToolResult> {
    if let Some(reason) = unoffered(&call, req) {
        return refuse(call, reason).await;
    }
    output::notify(Event::Tool(ToolActivity::Started(call.clone()))).await?;
    let started = Instant::now();
    let outcome = outcome(&call, tools::call(call.clone()).await);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match outcome {
        Outcome::Ran(result) => {
            let run = ToolRun::new(call, result.clone(), duration_ms);
            output::notify(Event::Tool(ToolActivity::Finished(run))).await?;
            Ok(result)
        }
        Outcome::Refused(reason) => refuse(call, reason).await,
    }
}

/// Why `call` is refused before it reaches the host: it names a tool that
/// was not in the request the model answered. This narrows what the model
/// may call; the host still gates every call.
fn unoffered(call: &ToolCall, req: &Request) -> Option<String> {
    if req.tools.iter().any(|tool| tool.name == call.name) {
        None
    } else {
        Some(format!("there is no tool named `{}`", call.name))
    }
}

/// How a call to the tools stack ended.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// The call ran, successfully or not: the model is told its result.
    Ran(ToolResult),
    /// The gates, or the host, refused the call for this reason.
    Refused(String),
}

/// What `tools::call` returning `result` means for `call`.
fn outcome(call: &ToolCall, result: aw::Result<ToolResult>) -> Outcome {
    match result {
        Ok(result) => Outcome::Ran(result),
        Err(aw::Error::Denied(reason)) => Outcome::Refused(reason),
        Err(error) => Outcome::Ran(ToolResult::error(&call.id, error.to_string())),
    }
}

async fn refuse(call: ToolCall, reason: String) -> aw::Result<ToolResult> {
    let (result, activity) = refusal(call, reason);
    output::notify(Event::Tool(activity)).await?;
    Ok(result)
}

/// The result the model is told for a refused call, and the activity the
/// output stack sees.
fn refusal(call: ToolCall, reason: String) -> (ToolResult, ToolActivity) {
    let result = ToolResult::error(&call.id, format!("the call was refused: {reason}"));
    (result, ToolActivity::Refused(ToolRefusal::new(call, reason)))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::future::{Future, ready};
    use std::task::{Context, Poll, Waker};

    use super::*;

    fn finish<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("the scripted step must complete without waiting"),
        }
    }

    fn call(name: &str) -> ToolCall {
        ToolCall::new("call_1", name, "{}")
    }

    fn offered() -> Request {
        Request::new(Vec::new()).with_tools([ToolSpec::without_args("read_file", "Reads a file.")])
    }

    #[test]
    fn queued_config_defaults_and_accepts_both_policies() {
        let default: Loop = serde_json::from_str("{}").unwrap();
        assert_eq!(default.queued, Queued::BetweenSteps);
        assert_eq!(default.max_steps, 100);
        for (text, expected) in [("between-steps", Queued::BetweenSteps), ("next-turn", Queued::NextTurn)] {
            let config: Loop = serde_json::from_value(serde_json::json!({"queued": text})).unwrap();
            assert_eq!(config.queued, expected);
        }
    }

    #[test]
    fn invalid_queued_config_is_an_invalid_input_error() {
        let result: aw::Result<Loop> = serde_json::from_str(r#"{"queued":"immediately"}"#).map_err(Into::into);
        let error = result.unwrap_err();
        assert!(matches!(error, aw::Error::InvalidInput(_)));
        let message = error.to_string();
        assert!(message.starts_with("invalid input:"), "{message}");
        assert!(
            message.contains("between-steps") && message.contains("next-turn"),
            "{message}"
        );
    }

    #[test]
    fn reload_config_defaults_and_accepts_both_policies() {
        let default: Loop = serde_json::from_str("{}").unwrap();
        assert_eq!(default.reload, Reload::NextStep);
        for (text, expected) in [("next-step", Reload::NextStep), ("next-turn", Reload::NextTurn)] {
            let config: Loop = serde_json::from_value(serde_json::json!({"reload": text})).unwrap();
            assert_eq!(config.reload, expected);
        }
    }

    #[test]
    fn invalid_reload_config_is_an_invalid_input_error() {
        let result: aw::Result<Loop> = serde_json::from_str(r#"{"reload":"immediately"}"#).map_err(Into::into);
        let error = result.unwrap_err();
        assert!(matches!(error, aw::Error::InvalidInput(_)));
        let message = error.to_string();
        assert!(message.starts_with("invalid input:"), "{message}");
        assert!(
            message.contains("next-step") && message.contains("next-turn"),
            "{message}"
        );
    }

    #[test]
    fn reload_follows_tool_results_and_any_waiting_messages_independently_of_queued() {
        let cases: &[(Queued, Reload, &[&str])] = &[
            (
                Queued::BetweenSteps,
                Reload::NextStep,
                &["tools", "take-waiting", "user", "step"],
            ),
            (
                Queued::BetweenSteps,
                Reload::NextTurn,
                &["tools", "take-waiting", "user"],
            ),
            (Queued::NextTurn, Reload::NextStep, &["tools", "step"]),
            (Queued::NextTurn, Reload::NextTurn, &["tools"]),
        ];
        for &(queued, reload, expected) in cases {
            let calls = RefCell::new(Vec::new());
            let results = vec![ToolResult::ok("first", "one"), ToolResult::ok("second", "two")];
            let flow = finish(finish_completion(
                results.clone(),
                queued,
                reload,
                |message| {
                    if message.role == Role::Tool {
                        assert_eq!(*message, Message::tool_results(results.clone()));
                        calls.borrow_mut().push("tools");
                    } else {
                        assert_eq!(*message, Message::user("waiting"));
                        calls.borrow_mut().push("user");
                    }
                    Ok(())
                },
                || {
                    calls.borrow_mut().push("take-waiting");
                    ready(Ok(vec![Message::user("waiting")]))
                },
                || {
                    calls.borrow_mut().push("step");
                    ready(Ok(aw::turn::StepOutcome::Reloaded))
                },
            ))
            .unwrap();
            assert!(flow.is_continue());
            assert_eq!(*calls.borrow(), expected, "{queued:?}, {reload:?}");
        }
    }

    #[test]
    fn a_turn_without_tool_calls_ends_without_a_step_boundary() {
        let flow = finish(finish_completion(
            Vec::new(),
            Queued::BetweenSteps,
            Reload::NextStep,
            |_| panic!("no tool results to append"),
            || async { panic!("waiting messages belong to the next turn") },
            || async { panic!("no step boundary without tool calls") },
        ))
        .unwrap();
        assert!(flow.is_break());
    }

    #[test]
    fn between_steps_takes_messages_after_appending_tool_results() {
        let messages = RefCell::new(Vec::new());
        let calls = RefCell::new(Vec::new());
        finish(Queued::BetweenSteps.finish_step(
            vec![ToolResult::ok("call", "done")],
            |message| {
                calls.borrow_mut().push("append");
                messages.borrow_mut().push(message.clone());
                Ok(())
            },
            || {
                calls.borrow_mut().push("take-waiting");
                let messages = messages.borrow();
                assert_eq!(messages.len(), 1);
                assert_eq!(messages[0].role, Role::Tool);
                ready(Ok(vec![Message::user("first"), Message::user("second")]))
            },
        ))
        .unwrap();
        assert_eq!(*calls.borrow(), ["append", "take-waiting", "append", "append"]);
        let messages = messages.borrow();
        assert_eq!(messages[1].role, Role::User);
        assert_eq!(messages[1].text(), "first");
        assert_eq!(messages[2].role, Role::User);
        assert_eq!(messages[2].text(), "second");
    }

    #[test]
    fn next_turn_never_calls_take_waiting() {
        let mut messages = Vec::new();
        finish(Queued::NextTurn.finish_step(
            vec![ToolResult::ok("call", "done")],
            |message| {
                messages.push(message.clone());
                Ok(())
            },
            || -> std::future::Ready<aw::Result<Vec<Message>>> {
                panic!("next-turn must leave the input queue alone");
            },
        ))
        .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::Tool);
    }

    #[test]
    fn a_failed_tool_result_append_does_not_take_messages() {
        let result = finish(Queued::BetweenSteps.finish_step(
            vec![ToolResult::ok("call", "done")],
            |_| Err(aw::Error::Denied("conversation".to_string())),
            || -> std::future::Ready<aw::Result<Vec<Message>>> {
                panic!("messages must stay queued when tool results cannot be saved");
            },
        ));
        assert_eq!(result, Err(aw::Error::Denied("conversation".to_string())));
    }

    #[test]
    fn a_queue_failure_propagates_after_tool_results_are_saved() {
        let mut messages = Vec::new();
        let error = aw::Error::Backend("input failed".to_string());
        let result = finish(finish_completion(
            vec![ToolResult::ok("call", "done")],
            Queued::BetweenSteps,
            Reload::NextStep,
            |message| {
                messages.push(message.clone());
                Ok(())
            },
            || ready(Err(error.clone())),
            || async { panic!("a failed step must not offer a reload") },
        ));
        assert_eq!(result, Err(error));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::Tool);
    }

    #[test]
    fn the_driver_never_asks_the_gates_itself() {
        let source = include_str!("lib.rs");
        let check = concat!("gate", "::check");
        assert!(
            !source.contains(check),
            "the host consults the gates; the driver must not"
        );
    }

    #[test]
    fn a_call_to_a_tool_that_was_not_offered_is_refused_by_the_driver() {
        assert_eq!(
            unoffered(&call("shell"), &offered()),
            Some("there is no tool named `shell`".into())
        );
        assert_eq!(unoffered(&call("read_file"), &offered()), None);
        let (result, activity) = refusal(call("shell"), "there is no tool named `shell`".into());
        assert!(result.is_error);
        assert_eq!(result.text(), "the call was refused: there is no tool named `shell`");
        assert_eq!(
            activity,
            ToolActivity::Refused(ToolRefusal::new(call("shell"), "there is no tool named `shell`"))
        );
    }

    #[test]
    fn a_call_the_gates_deny_is_refused_with_their_reason() {
        let denied = outcome(&call("read_file"), Err(aw::Error::Denied("the user said no".into())));
        assert_eq!(denied, Outcome::Refused("the user said no".into()));
        let (result, activity) = refusal(call("read_file"), "the user said no".into());
        assert_eq!(result.call_id, "call_1");
        assert!(result.is_error);
        assert_eq!(result.text(), "the call was refused: the user said no");
        assert_eq!(
            activity,
            ToolActivity::Refused(ToolRefusal::new(call("read_file"), "the user said no"))
        );
    }

    #[test]
    fn other_failures_are_results_the_model_sees() {
        let ran = outcome(&call("read_file"), Err(aw::Error::Backend("disk on fire".into())));
        assert_eq!(ran, Outcome::Ran(ToolResult::error("call_1", "disk on fire")));
        let ok = ToolResult::ok("call_1", "contents");
        assert_eq!(outcome(&call("read_file"), Ok(ok.clone())), Outcome::Ran(ok));
    }
}
