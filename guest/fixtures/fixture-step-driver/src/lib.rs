//! Script a driver's first turn to exercise the SDK's step outcomes.
//! Each step lists tools, runs its calls and offers a boundary. A script
//! can skip the boundary or try it during a call or an unread stream. A step
//! with `waiting` first takes a message the user sent during the turn.
//!
//! As a second entry it is input middleware that implements only `next`, or
//! a tools hook with one tool, `match`: what the SDK's macros make of them is
//! only seen with a hook below. A manifest names the one it wants in `kind`.

use std::convert::Infallible;
use std::pin::pin;
use std::time::Duration;

use aw::prelude::*;
use aw::turn::{self, StepOutcome};
use aw::{commands, context, input, model, output, tools};
use futures::future::{Either, select};
use serde::Deserialize;

#[derive(Deserialize)]
struct Script {
    steps: String,
}

#[derive(Deserialize)]
struct Step {
    calls: Vec<Call>,
    step: Option<String>,
    command: Option<String>,
    #[serde(default)]
    waiting: bool,
}

#[derive(Deserialize)]
struct Call {
    name: String,
    arguments: serde_json::Value,
}

#[aw::hook]
impl Driver for Script {
    async fn run(&self) -> aw::Result<()> {
        let mut trace = Vec::new();
        let mut steps: Vec<Step> = serde_json::from_str(&self.steps)?;
        output::notify(Event::SessionStart).await?;
        while let Some(message) = input::next().await? {
            trace.push(format!("input: {}", message.text()));
            output::notify(Event::TurnStart).await?;
            for step in std::mem::take(&mut steps) {
                trace.push(tool_names().await?);
                step.run(&mut trace).await?;
            }
            trace.push(tool_names().await?);
            let req = context::prepare(Request::new(vec![message])).await?;
            trace.extend(req.system);
            output::notify(Event::TurnEnd).await?;
        }
        aw::State::new("trace").set(&trace)?;
        output::notify(Event::SessionEnd).await
    }
}

#[aw::hook]
impl Input for Script {
    async fn next(&self, next: &Next<Self>) -> aw::Result<Option<Message>> {
        next.next().await
    }
}

#[aw::tools]
impl Script {
    /// Says it matched.
    ///
    /// Takes nothing.
    fn r#match(&self) -> Result<String, Infallible> {
        Ok("matched".to_string())
    }
}

impl Step {
    async fn run(self, trace: &mut Vec<String>) -> aw::Result<()> {
        if self.waiting {
            trace.push(waiting().await?);
        }
        if let Some(command) = self.command {
            let answer = commands::run(&command).await;
            trace.push(format!("{command}: {answer:?}"));
        }
        let boundary = self.step.as_deref().unwrap_or("after");
        for (index, call) in self.calls.into_iter().enumerate() {
            let call = ToolCall::new(index.to_string(), call.name, call.arguments.to_string());
            let name = call.name.clone();
            let result = if boundary == "during" && index == 0 {
                // Poll the tool call first, then ask for a boundary.
                let (result, outcome) = futures::join!(tools::call(call), turn::step());
                trace.push(format!("step during call: {}", describe(outcome?)));
                result?
            } else {
                tools::call(call).await?
            };
            let status = if result.is_error { "error" } else { "ok" };
            trace.push(format!("call {name}: {status}: {}", result.text()));
        }
        match boundary {
            "after" => trace.push(format!("step: {}", describe(turn::step().await?))),
            "stream" => {
                let stream = model::complete(Request::new(Vec::new())).await;
                trace.push(format!("step during stream: {}", describe(turn::step().await?)));
                trace.push(stream.text().await?);
            }
            _ => {}
        }
        Ok(())
    }
}

fn describe(outcome: StepOutcome) -> &'static str {
    match outcome {
        StepOutcome::Unchanged => "unchanged",
        StepOutcome::Reloaded => "reloaded",
        StepOutcome::Deferred => "deferred",
        _ => "unknown",
    }
}

/// The messages waiting, once the input stack says there are some.
async fn waiting() -> aw::Result<String> {
    let ready = pin!(input::waiting());
    let limit = pin!(aw::sleep(Duration::from_secs(10)));
    match select(ready, limit).await {
        Either::Left((ready, _)) => ready?,
        Either::Right(_) => return Ok("waiting: nothing in time".to_string()),
    }
    let messages: Vec<String> = input::take_waiting().await?.iter().map(Message::text).collect();
    Ok(format!("waiting: {}", messages.join(", ")))
}

async fn tool_names() -> aw::Result<String> {
    let names: Vec<String> = tools::list().await?.into_iter().map(|tool| tool.name).collect();
    Ok(format!("tools: {}", names.join(", ")))
}
