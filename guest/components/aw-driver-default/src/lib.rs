//! The default driver: reads a user message, completes it with the model and
//! runs the tool calls the model asks for until it answers without any, then
//! waits for the next message.
//!
//! A tool call is offered to the gates, then run; a call the gates deny, or
//! to a tool that was not offered, goes back to the model as a failed result
//! and the loop goes on. A failed completion ends the turn; in a one-shot run
//! it ends the run with the error.
//!
//! The lifecycle stack hears `session-start`, `turn-end` after each turn,
//! `error` for each failure, and `session-end`, also when the session ends
//! with an error.

use std::time::Instant;

use aw::prelude::*;
use aw::{Conversation, ToolRefusal, ToolRun, context, gate, input, lifecycle, model, output, terminal, tools};
use serde::Deserialize;

/// The driver's config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Loop {
    /// The most completions in one turn, so a model that keeps calling tools
    /// cannot run forever.
    #[serde(default = "default_max_steps")]
    max_steps: u32,
}

fn default_max_steps() -> u32 {
    100
}

#[aw::hook]
impl Driver for Loop {
    async fn run(&self) -> aw::Result<()> {
        lifecycle::notify(LifecycleEvent::SessionStart).await?;
        let session = self.turns().await;
        if let Err(error) = &session {
            // The session's own error is the one to report.
            let _ = lifecycle::notify(LifecycleEvent::Error(error.to_string())).await;
        }
        let ended = lifecycle::notify(LifecycleEvent::SessionEnd).await;
        session.and(ended)
    }
}

impl Loop {
    /// Runs turns until the input ends. In a chat a failed turn is reported
    /// and the chat goes on; otherwise it ends the session.
    async fn turns(&self) -> aw::Result<()> {
        while let Some(message) = input::next().await? {
            Conversation::append(&message)?;
            match self.turn().await {
                Err(error) if terminal::info().chat => {
                    lifecycle::notify(LifecycleEvent::Error(error.to_string())).await?;
                }
                Err(error) => return Err(error),
                Ok(()) => {}
            }
            lifecycle::notify(LifecycleEvent::TurnEnd).await?;
        }
        Ok(())
    }

    /// Completes and runs tools until the model answers without tool calls.
    /// A failure is shown to the user before it is returned.
    async fn turn(&self) -> aw::Result<()> {
        for _ in 0..self.max_steps {
            let req = match request().await {
                Ok(req) => req,
                Err(error) => return Err(show(error).await),
            };
            let rendered = output::render(complete(req.clone())).await?;
            if !rendered.message.is_empty() {
                Conversation::append(&rendered.message)?;
            }
            if rendered.calls.is_empty() {
                return Ok(());
            }
            let mut results = Vec::with_capacity(rendered.calls.len());
            for call in rendered.calls {
                results.push(run_tool(call, &req).await?);
            }
            Conversation::append(&Message::tool_results(results))?;
        }
        Err(show(aw::Error::Backend(format!(
            "the model called tools {} times in one turn, so the turn was stopped; raise `max_steps` in the driver's config to allow more",
            self.max_steps
        )))
        .await)
    }
}

/// The request for the next completion: the conversation and the tools on
/// offer, as the context stack prepares it.
async fn request() -> aw::Result<Request> {
    let tools = tools::list().await?;
    context::prepare(Request {
        system: Vec::new(),
        messages: Conversation::load()?.into_messages(),
        tools,
        params: Vec::new(),
    })
    .await
}

/// Shows `error` the way the output stack shows a failed completion, and
/// returns it.
async fn show(error: aw::Error) -> aw::Error {
    match output::render(Events::failed(error.clone())).await {
        Err(shown) => shown,
        Ok(_) => error,
    }
}

/// The model's events for `req`, starting at once so the output hook shows
/// progress while the model hook connects. A completion that fails to start
/// arrives as its error event.
fn complete(req: Request) -> Events {
    let (mut sender, events) = Events::channel();
    aw::spawn(async move {
        match model::complete(req).await {
            Ok(mut stream) => {
                while let Some(event) = stream.next().await {
                    if sender.send(event).await.is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                let _ = sender.send(ModelEvent::Error(error)).await;
            }
        }
    });
    events
}

/// Runs `call` if it was offered and a gate allows it, and returns what the
/// model is told.
async fn run_tool(call: ToolCall, req: &Request) -> aw::Result<ToolResult> {
    if !req.offers(&call.name) {
        let reason = format!("there is no tool named `{}`", call.name);
        return refuse(call, reason).await;
    }
    let call = match gate::check(call.clone()).await? {
        Decision::Allow(allowed) => allowed,
        Decision::Deny(reason) => return refuse(call, reason).await,
        Decision::Pass => return refuse(call, "no gate allowed the call".to_string()).await,
    };
    output::show_tool(ToolActivity::Started(call.clone())).await?;
    let started = Instant::now();
    let result = match tools::call(call.clone()).await {
        Ok(CallOutcome::Handled(result)) => result,
        Ok(CallOutcome::NotMine) => ToolResult::error(&call.id, format!("no tools hook runs `{}`", call.name)),
        Err(error) => ToolResult::error(&call.id, error.to_string()),
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    output::show_tool(ToolActivity::Finished(ToolRun {
        call,
        result: result.clone(),
        duration_ms,
    }))
    .await?;
    Ok(result)
}

async fn refuse(call: ToolCall, reason: String) -> aw::Result<ToolResult> {
    let result = ToolResult::error(&call.id, format!("the call was refused: {reason}"));
    output::show_tool(ToolActivity::Refused(ToolRefusal { call, reason })).await?;
    Ok(result)
}
