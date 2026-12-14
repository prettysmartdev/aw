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

use std::time::Instant;

use aw::prelude::*;
use aw::{Conversation, ToolRefusal, ToolRun, context, driver, input, model, output, terminal, tools};
use serde::Deserialize;

/// The driver's config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Loop {
    /// The most completions in one turn, so a model that keeps calling tools
    /// cannot run forever.
    #[serde(default = "default_max_steps")]
    #[config(default = 100)]
    max_steps: u32,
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
            Conversation::append(&message)?;
            output::notify(Event::TurnStart).await?;
            let turn = match self.turn().await {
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
    async fn turn(&self) -> Result<(), Failure> {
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
            if completion.calls.is_empty() {
                return Ok(());
            }
            let mut results = Vec::with_capacity(completion.calls.len());
            for call in completion.calls {
                results.push(run_tool(call, &req).await?);
            }
            Conversation::append(&Message::tool_results(results))?;
        }
        Err(Failure::new(aw::Error::Backend(format!(
            "the model called tools {} times in one turn, so the turn was stopped; raise `max_steps` in the driver's config to allow more",
            self.max_steps
        ))))
    }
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
    use super::*;

    fn call(name: &str) -> ToolCall {
        ToolCall::new("call_1", name, "{}")
    }

    fn offered() -> Request {
        Request::new(Vec::new()).with_tools([ToolSpec::without_args("read_file", "Reads a file.")])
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
