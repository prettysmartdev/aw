//! Test fixture: a loop driver that records what happens in a trace.
//!
//! It runs the classic loop (input, context, model, output, tools) until
//! input ends, then makes each tool call listed in its `tool_calls` config.
//! It tells the output stack every progress item of every tool call, and
//! with `activity = "true"` that each call started and finished.
//! With `parallel = "true"` it runs a step's tool calls all at once instead
//! of one after another, as a driver may.
//! With `eager = "true"` it makes each tool call as soon as its event arrives,
//! while the completion still streams, as a driver may.
//! It never asks the gates: the host does, for every tool call. After each
//! step's tool results it takes the user messages waiting in the input stack
//! (`input.take-waiting`) into the turn, each traced as `waiting: <text>`.
//! Every step is appended to the `trace` state key, one line each, so host
//! tests can check ordering, stacking and failures.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/driver",
        path: [
            "../../../wit/deps/clocks.wit",
            "../../../wit/deps/random.wit",
            "../../../wit/deps/filesystem.wit",
            "../../../wit/deps/sockets.wit",
            "../../../wit/deps/cli.wit",
            "../../../wit/deps/http.wit",
            "../../../wit/deps/config.wit",
            "../../../wit/aw-hooks",
            "../../../wit/aw-host",
            "../../../wit/aw-worlds",
        ],
        generate_all,
    });

    use super::Driver;
    export!(Driver);
}

use bindings::*;

use aw::hooks::types::{
    Event, HookError, Message, ModelEvent, Part, Request, ResultPart, Role, ToolActivity, ToolCall, ToolResult,
    ToolRun, ToolUpdate,
};
use aw::hooks::{context, input, model, output, tools};
use aw::host::state;

struct Driver;

impl exports::aw::hooks::driver::Guest for Driver {
    async fn run() -> Result<(), HookError> {
        let mut trace = Trace::default();
        output::notify(Event::SessionStart).await?;
        let mut messages = Vec::new();
        while let Some(message) = input::next().await? {
            trace.push(format!("input: {}", text(&message)));
            messages.push(message);
            output::notify(Event::TurnStart).await?;
            run_turn(&mut messages, &mut trace).await?;
            output::notify(Event::TurnEnd).await?;
        }
        for call in scripted_calls() {
            let line = match call_tool(&call).await {
                Ok(result) => describe(&call, &result),
                Err(error) => format!("call {}: hook-error: {}", call.name, describe_error(&error)),
            };
            trace.push(line);
        }
        output::notify(Event::SessionEnd).await?;
        Ok(())
    }
}

async fn run_turn(messages: &mut Vec<Message>, trace: &mut Trace) -> Result<(), HookError> {
    loop {
        let request = Request {
            system: Vec::new(),
            messages: messages.clone(),
            tools: tools::list().await?,
            params: Vec::new(),
            meta: Vec::new(),
        };
        let request = context::prepare(request).await?;
        trace.push(format!("system: {}", request.system.join(" | ")));
        let eager = config("eager").as_deref() == Some("true");
        let mut stream = model::complete(request).await;
        let (mut events, mut early) = (Vec::new(), Vec::new());
        while let Some(event) = stream.next().await {
            if let (true, ModelEvent::ToolCall(call)) = (eager, &event) {
                early.push(answer(call.clone()).await);
            }
            events.push(event);
        }
        let (message, calls) = render(events).await?;
        trace.push(format!("assistant: {}", text(&message)));
        messages.push(message);
        if calls.is_empty() {
            return Ok(());
        }
        let results = if eager {
            early
        } else if config("parallel").as_deref() == Some("true") {
            join_all(calls.iter().cloned().map(answer).collect()).await
        } else {
            let mut results = Vec::new();
            for call in &calls {
                results.push(answer(call.clone()).await);
            }
            results
        };
        for (call, result) in calls.iter().zip(results) {
            trace.push(describe(call, &result));
            messages.push(Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult(result)],
            });
        }
        for message in input::take_waiting().await? {
            trace.push(format!("waiting: {}", text(&message)));
            messages.push(message);
        }
    }
}

/// The result of `call`, also when it failed. The host asks the gates; a
/// denied call is `denied`.
async fn answer(call: ToolCall) -> ToolResult {
    match call_tool(&call).await {
        Ok(result) => result,
        Err(error) => error_result(&call, &describe_error(&error)),
    }
}

/// Calls `call` through the host, telling the output stack each progress
/// item as it arrives, then answers with the result. With
/// `activity = "true"` it also tells the output stack the call started and,
/// when it ran, finished.
async fn call_tool(call: &ToolCall) -> Result<ToolResult, HookError> {
    let activity = config("activity").as_deref() == Some("true");
    if activity {
        output::notify(Event::Tool(ToolActivity::Started(call.clone()))).await?;
    }
    let (mut progress, result) = tools::call(call.clone()).await;
    while let Some(item) = progress.next().await {
        let update = ToolUpdate {
            call_id: call.id.clone(),
            progress: item,
        };
        output::notify(Event::Tool(ToolActivity::Progress(update))).await?;
    }
    let result = result.await;
    if activity && let Ok(result) = &result {
        let run = ToolRun {
            call: call.clone(),
            result: result.clone(),
            duration_ms: 0,
        };
        output::notify(Event::Tool(ToolActivity::Finished(run))).await?;
    }
    result
}

/// Shows `events` with the output stack and assembles the assistant message
/// and its tool calls from them. A completion's error leaves the message
/// with the text that arrived.
async fn render(events: Vec<ModelEvent>) -> Result<(Message, Vec<ToolCall>), HookError> {
    let (mut writer, reader) = wit_stream::new::<ModelEvent>();
    let shown = events.clone();
    wit_bindgen::spawn_local(async move {
        writer.write_all(shown).await;
    });
    output::render(reader).await?;
    let mut text = String::new();
    let mut calls = Vec::new();
    for event in events {
        match event {
            ModelEvent::TextDelta(delta) => text.push_str(&delta),
            ModelEvent::ToolCall(call) => calls.push(call),
            _ => {}
        }
    }
    let mut parts = vec![Part::Text(text)];
    parts.extend(calls.iter().cloned().map(Part::ToolCall));
    let message = Message {
        role: Role::Assistant,
        parts,
    };
    Ok((message, calls))
}

fn scripted_calls() -> Vec<ToolCall> {
    let Ok(Some(json)) = wasi::config::store::get("tool_calls") else {
        return Vec::new();
    };
    let calls: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap_or_default();
    calls
        .iter()
        .enumerate()
        .map(|(index, call)| ToolCall {
            id: format!("scripted-{index}"),
            name: call["name"].as_str().unwrap_or_default().to_string(),
            arguments: call["arguments"].to_string(),
        })
        .collect()
}

fn text(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn error_result(call: &ToolCall, content: &str) -> ToolResult {
    ToolResult {
        call_id: call.id.clone(),
        content: vec![ResultPart::Text(content.to_string())],
        is_error: true,
        status: None,
        ext: Vec::new(),
    }
}

fn describe(call: &ToolCall, result: &ToolResult) -> String {
    let status = if result.is_error { "error" } else { "ok" };
    let content: String = result
        .content
        .iter()
        .filter_map(|part| match part {
            ResultPart::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    format!("call {}: {status}: {content}", call.name)
}

fn describe_error(error: &HookError) -> String {
    match error {
        HookError::Unsupported => "unsupported".to_string(),
        HookError::InvalidInput(message) => format!("invalid-input: {message}"),
        HookError::Backend(message) => format!("backend: {message}"),
        HookError::Denied(message) => format!("denied: {message}"),
        HookError::Failed(message) => format!("failed: {message}"),
        HookError::Unavailable(message) => format!("unavailable: {message}"),
    }
}

/// The trace, saved to state after every line so it survives a failed run.
#[derive(Default)]
struct Trace(Vec<String>);

impl Trace {
    fn push(&mut self, line: String) {
        self.0.push(line);
        let _ = state::set("trace", self.0.join("\n").as_bytes());
    }
}

/// Runs every future at once and returns their outputs in order.
async fn join_all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut pending: Vec<Option<std::pin::Pin<Box<F>>>> =
        futures.into_iter().map(|future| Some(Box::pin(future))).collect();
    let mut done: Vec<Option<F::Output>> = pending.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        for (slot, out) in pending.iter_mut().zip(done.iter_mut()) {
            if let Some(future) = slot
                && let std::task::Poll::Ready(value) = future.as_mut().poll(cx)
            {
                *out = Some(value);
                *slot = None;
            }
        }
        if pending.iter().all(Option::is_none) {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    done.into_iter().flatten().collect()
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}
