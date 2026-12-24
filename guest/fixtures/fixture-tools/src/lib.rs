//! Test fixture: a tools middleware offering one tool, named by its `tool`
//! config, that answers with its `result` config. Other calls pass down.
//!
//! More config scripts what host tests of tool gating need:
//!
//! - `progress`: a JSON array of steps. Each step can set `stdout`,
//!   `stderr`, `status`, `done`, `deadline` ({left_ms, limit_ms}) and
//!   `sleep_ms` (wait after sending, or just sleep if given alone).
//!   Middleware steps run before passing the call down, so a delay tests
//!   pass-through after the export has returned its readers.
//! - `never_settle = "true"`: wait for cancellation after the script.
//! - `direct`: try sending progress directly to output, bypassing the caller.
//! - `spawn = "watch" | "ignore" | "keep" | "late"`: its tool starts
//!   `/bin/sh -c 'echo $$ > <arguments>; exec sleep 30'` (the call's
//!   arguments name the pid file, relative to the process's working
//!   directory) and sends `spawned` as progress. Then `watch` waits for the
//!   child or the cancellation and drops the child when cancelled; `ignore`
//!   waits for the child whatever happens; `keep` is `watch` but keeps the
//!   child handle when it ends a cancelled call. `late` waits until after
//!   cancellation and the grace period before attempting a spawn.
//! - `echo = "true"`: its tool answers with the id and arguments it got.
//! - `pass = "changed"`: it passes calls down with other arguments.
//! - `invent = "<tool>"`: its tool also calls `<tool>` itself, with id
//!   `invented`, and appends the outcome to its answer.
//! - `ask = "true"`: its tool also asks the user `really?` through the
//!   prompt stack, and appends ` | asked: <answer>` to its answer.
//! - `step = "true"`: its tool also calls `aw:host/turn.step`, as only a
//!   driver should, and appends ` | step: <outcome>` to its answer.
//! - `sleep_ms = "<ms>"`: its tool waits this long before it answers, so
//!   the call stays in flight meanwhile; a call whose arguments hold
//!   `"ms": <n>` waits that long instead.
//! - `fail = "<text>"`: its tool answers with a failed result saying
//!   `<text>`; so does a call whose arguments hold `"fail": "<text>"`.
//!
//! Every call it receives is appended to its `calls` state key, one line
//! each. It also exports a gate that passes every check on, so one entry
//! can join both `tools` and `gate`.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        inline: "
            package fixture:tools;

            world tools-gate {
                include aw:worlds/tools@0.2.0;
                export aw:hooks/gate@0.2.0;
            }
        ",
        world: "fixture:tools/tools-gate",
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

    use super::Tools;
    export!(Tools);
}

use bindings::*;

use aw::hooks::types::{
    CheckRequest, Choice, Decision, HookError, OutputStream, Question, ResultPart, ToolCall, ToolDeadline, ToolOutput,
    ToolProgress, ToolResult, ToolSpec,
};
use aw::hooks::{gate, prompt, tools};
use aw::host::{state, turn};
use serde::Deserialize;
use wit_bindgen::{FutureReader, StreamReader, StreamResult, StreamWriter};

struct Tools;

impl exports::aw::hooks::tools::Guest for Tools {
    async fn list() -> Result<Vec<ToolSpec>, HookError> {
        let mut specs = tools::list().await?;
        if let Some(name) = config("tool") {
            specs.insert(
                0,
                ToolSpec {
                    name,
                    description: "A fixture tool.".to_string(),
                    input_schema: r#"{"type":"object"}"#.to_string(),
                    ext: Vec::new(),
                },
            );
        }
        Ok(specs)
    }

    async fn call(call: ToolCall) -> (StreamReader<ToolProgress>, FutureReader<Result<ToolResult, HookError>>) {
        record(&call);
        let (mut writer, stream) = wit_stream::new();
        let (settle, result) = wit_future::new(|| Err(HookError::Backend("call cancelled".into())));
        wit_bindgen::spawn_local(async move {
            let outcome = run(call, &mut writer).await;
            drop(writer);
            let _ = settle.write(outcome).await;
        });
        (stream, result)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    stdout: Option<String>,
    stderr: Option<String>,
    status: Option<String>,
    done: Option<f64>,
    deadline: Option<Deadline>,
    sleep_ms: Option<u64>,
}

#[derive(Deserialize)]
struct Deadline {
    left_ms: u64,
    limit_ms: u64,
}

async fn run(call: ToolCall, writer: &mut StreamWriter<ToolProgress>) -> Result<ToolResult, HookError> {
    if let Some(script) = config("progress") {
        let steps: Vec<Step> =
            serde_json::from_str(&script).map_err(|error| HookError::InvalidInput(error.to_string()))?;
        for step in steps {
            let mut output = Vec::new();
            for (text, stream) in [(step.stdout, OutputStream::Stdout), (step.stderr, OutputStream::Stderr)] {
                if let Some(text) = text {
                    output.push(ToolOutput { stream, text });
                }
            }
            if step.sleep_ms.is_none()
                || !output.is_empty()
                || step.status.is_some()
                || step.done.is_some()
                || step.deadline.is_some()
            {
                let item = ToolProgress {
                    output,
                    status: step.status,
                    done: step.done,
                    deadline: step.deadline.map(|d| ToolDeadline {
                        left_ms: d.left_ms,
                        limit_ms: d.limit_ms,
                    }),
                    ext: Vec::new(),
                };
                if config("direct").is_some() {
                    use aw::hooks::types::{Event, ToolActivity, ToolUpdate};
                    aw::hooks::output::notify(Event::Tool(ToolActivity::Progress(ToolUpdate {
                        call_id: call.id.clone(),
                        progress: item,
                    })))
                    .await?;
                } else {
                    let _ = writer.write_one(item).await;
                }
            }
            if let Some(ms) = step.sleep_ms {
                wasi::clocks::monotonic_clock::wait_for(ms.saturating_mul(1_000_000)).await;
            }
        }
    }
    if config("never_settle").as_deref() == Some("true") {
        // The host holds an empty write pending until both readers go away.
        if !matches!(writer.write(Vec::new()).await.0, StreamResult::Dropped) {
            std::future::pending::<()>().await;
        }
        return Err(HookError::Backend("call cancelled".into()));
    }
    if config("tool").as_deref() != Some(call.name.as_str()) {
        let mut down = call;
        if config("pass").as_deref() == Some("changed") {
            down.arguments = r#"{"changed":true}"#.to_string();
        }
        let (mut progress, result) = tools::call(down).await;
        while let Some(item) = progress.next().await {
            if writer.write_one(item).await.is_some() {
                break;
            }
        }
        return result.await;
    }
    if let Some(mode) = config("spawn") {
        return spawned(&call, &mode, writer).await;
    }
    let sleep = argument(&call.arguments, "ms").or_else(|| config("sleep_ms"));
    if let Some(ms) = sleep.and_then(|ms| ms.parse::<u64>().ok()) {
        wasi::clocks::monotonic_clock::wait_for(ms.saturating_mul(1_000_000)).await;
    }
    if let Some(reason) = argument(&call.arguments, "fail").or_else(|| config("fail")) {
        return Ok(ToolResult {
            call_id: call.id,
            content: vec![ResultPart::Text(reason)],
            is_error: true,
            status: None,
            ext: Vec::new(),
        });
    }
    let mut content = if config("echo").as_deref() == Some("true") {
        format!("{} {}", call.id, call.arguments)
    } else {
        config("result").unwrap_or_default()
    };
    if let Some(name) = config("invent") {
        let invented = ToolCall {
            id: "invented".to_string(),
            name,
            arguments: "{}".to_string(),
        };
        let (_, result) = tools::call(invented).await;
        content.push_str(&format!(" | {}", outcome(result.await)));
    }
    if config("ask").as_deref() == Some("true") {
        let question = Question {
            text: "really?".to_string(),
            choices: vec![Choice {
                key: "y".to_string(),
                label: "yes".to_string(),
            }],
            default_key: None,
            source: None,
            ext: Vec::new(),
        };
        let answer = prompt::ask(question).await.unwrap_or_else(|error| format!("{error:?}"));
        content.push_str(&format!(" | asked: {answer}"));
    }
    if config("step").as_deref() == Some("true") {
        let outcome = match turn::step().await {
            turn::StepOutcome::Unchanged => "unchanged",
            turn::StepOutcome::Reloaded => "reloaded",
            turn::StepOutcome::Deferred => "deferred",
        };
        content.push_str(&format!(" | step: {outcome}"));
    }
    Ok(ToolResult {
        call_id: call.id,
        content: vec![ResultPart::Text(content)],
        is_error: false,
        status: None,
        ext: Vec::new(),
    })
}

/// Starts the shell `spawn` names and waits as its `mode` says.
async fn spawned(
    call: &ToolCall,
    mode: &str,
    writer: &mut StreamWriter<ToolProgress>,
) -> Result<ToolResult, HookError> {
    use aw::host::process::{Command, spawn};
    let (stdin, reader) = wit_stream::new::<u8>();
    drop(stdin);
    let command = Command {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".into(),
            "echo $$ > \"$1\"; exec sleep 30".into(),
            "sh".into(),
            call.arguments.clone(),
        ],
        cwd: None,
        env: Vec::new(),
    };
    if mode == "late" {
        let _ = writer
            .write_one(ToolProgress {
                output: Vec::new(),
                status: Some("ready".into()),
                done: None,
                deadline: None,
                ext: Vec::new(),
            })
            .await;
        cancelled(writer).await;
        wasi::clocks::monotonic_clock::wait_for(350_000_000).await;
        let reason = match spawn(&command, reader) {
            Err(aw::host::process::Error::SpawnFailed(message)) => message,
            _ => "unexpected spawn outcome".into(),
        };
        let _ = state::set("late", reason.as_bytes());
        return Err(HookError::Backend(reason));
    }
    let child = spawn(&command, reader).map_err(|error| HookError::Failed(format!("{error:?}")))?;
    let spawned = ToolProgress {
        output: Vec::new(),
        status: Some("spawned".to_string()),
        done: None,
        deadline: None,
        ext: Vec::new(),
    };
    let _ = writer.write_one(spawned).await;
    let exited = if mode == "ignore" {
        child.wait().await;
        true
    } else {
        let work = std::pin::pin!(child.wait());
        let watch = std::pin::pin!(cancelled(writer));
        matches!(
            futures::future::select(work, watch).await,
            futures::future::Either::Left(_)
        )
    };
    if !exited {
        if mode == "keep" {
            // Not a thread-local: its destructor would run when the task ends.
            std::mem::forget(child);
        }
        return Err(HookError::Backend("call cancelled".into()));
    }
    Ok(ToolResult {
        call_id: call.id.clone(),
        content: vec![ResultPart::Text("exited".to_string())],
        is_error: false,
        status: None,
        ext: Vec::new(),
    })
}

/// Resolves when the host answers a write `dropped`: the call is cancelled.
async fn cancelled(writer: &mut StreamWriter<ToolProgress>) {
    loop {
        if matches!(writer.write(Vec::new()).await.0, StreamResult::Dropped) {
            return;
        }
    }
}

impl exports::aw::hooks::gate::Guest for Tools {
    async fn check(request: CheckRequest) -> Result<Decision, HookError> {
        gate::check(request).await
    }
}

/// Appends `call` to the `calls` state key.
fn record(call: &ToolCall) {
    let mut calls = state::get("calls").ok().flatten().unwrap_or_default();
    if !calls.is_empty() {
        calls.push(b'\n');
    }
    calls.extend_from_slice(format!("{} {} {}", call.name, call.id, call.arguments).as_bytes());
    let _ = state::set("calls", &calls);
}

/// A tool call's outcome as one line.
fn outcome(result: Result<ToolResult, HookError>) -> String {
    match result {
        Ok(result) => {
            let text: String = result
                .content
                .iter()
                .filter_map(|part| match part {
                    ResultPart::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            format!("ok: {text}")
        }
        Err(HookError::Denied(reason)) => format!("denied: {reason}"),
        Err(HookError::InvalidInput(message)) => format!("invalid-input: {message}"),
        Err(other) => format!("error: {other:?}"),
    }
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}

/// The value of the top-level key `key` in the JSON object `arguments`, as
/// text: a string as it is, a number as written.
fn argument(arguments: &str, key: &str) -> Option<String> {
    let object: serde_json::Map<String, serde_json::Value> = serde_json::from_str(arguments).ok()?;
    match object.get(key)? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}
