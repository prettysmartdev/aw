//! Test fixture: a tools hook whose tools exercise capabilities, so host tests
//! can check what a grant allows and what deny-by-default refuses.
//!
//! Tools: `read_file {path}`, `write_file {path, content}`, `env {name}`,
//! `http_get {url}`, `run {program, args, cwd, env, stdin}`, `state_get {key}`,
//! `state_set {key, value}`, `state_keys`, `conversation_append {text}` and
//! `conversation_length`. Each answers with what happened; failures are
//! results with `is-error` set, never traps.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/tools",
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

    use super::Sandbox;
    export!(Sandbox);
}

use bindings::*;

use aw::hooks::types::{HookError, Message, Part, ResultPart, Role, ToolCall, ToolResult, ToolSpec};
use serde_json::Value;
use wasi::http::types::{ErrorCode, Fields, Request, Scheme};

struct Sandbox;

impl exports::aw::hooks::tools::Guest for Sandbox {
    async fn list() -> Result<Vec<ToolSpec>, HookError> {
        Ok([
            "read_file",
            "write_file",
            "env",
            "http_get",
            "run",
            "state_get",
            "state_set",
            "state_keys",
            "conversation_append",
            "conversation_length",
        ]
        .into_iter()
        .map(|name| ToolSpec {
            name: name.to_string(),
            description: format!("Fixture tool {name}."),
            input_schema: r#"{"type":"object"}"#.to_string(),
            ext: Vec::new(),
        })
        .collect())
    }

    async fn call(
        call: ToolCall,
    ) -> (
        wit_bindgen::StreamReader<aw::hooks::types::ToolProgress>,
        wit_bindgen::FutureReader<Result<ToolResult, HookError>>,
    ) {
        let (_, stream) = wit_stream::new();
        let (settle, result) = wit_future::new(|| Err(HookError::Backend("call cancelled".into())));

        wit_bindgen::spawn_local(async move {
            let outcome = run_tool(call).await;
            let _ = settle.write(outcome).await;
        });
        (stream, result)
    }
}

async fn run_tool(call: ToolCall) -> Result<ToolResult, HookError> {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let arg = |name: &str| args[name].as_str().unwrap_or_default().to_string();
    let outcome = match call.name.as_str() {
        "read_file" => std::fs::read_to_string(arg("path")).map_err(|e| e.to_string()),
        "write_file" => std::fs::write(arg("path"), arg("content"))
            .map(|()| "written".to_string())
            .map_err(|e| e.to_string()),
        "env" => std::env::var(arg("name")).map_err(|e| e.to_string()),
        "http_get" => http_get(&arg("url")).await,
        "run" => run(&args).await,
        "state_get" => aw::host::state::get(&arg("key"))
            .map(|value| value.map_or("none".to_string(), |bytes| String::from_utf8_lossy(&bytes).into_owned()))
            .map_err(|e| format!("{e:?}")),
        "state_set" => aw::host::state::set(&arg("key"), arg("value").as_bytes())
            .map(|()| "set".to_string())
            .map_err(|e| format!("{e:?}")),
        "state_keys" => aw::host::state::keys("")
            .map(|keys| format!("[{}]", keys.join(", ")))
            .map_err(|e| format!("{e:?}")),
        "conversation_append" => {
            let message = Message {
                role: Role::User,
                parts: vec![Part::Text(arg("text"))],
            };
            aw::host::conversation::append(&message)
                .map(|()| "appended".to_string())
                .map_err(|e| format!("{e:?}"))
        }
        "conversation_length" => Ok(aw::host::conversation::length().to_string()),
        _ => return Err(HookError::InvalidInput(format!("no tool named `{}`", call.name))),
    };
    let (content, is_error) = match outcome {
        Ok(content) => (content, false),
        Err(error) => (error, true),
    };
    Ok(ToolResult {
        call_id: call.id,
        content: vec![ResultPart::Text(content)],
        is_error,
        status: None,
        ext: Vec::new(),
    })
}

async fn http_get(url: &str) -> Result<String, String> {
    let (scheme, rest) = url.split_once("://").ok_or("url needs a scheme")?;
    let (authority, path) = match rest.find('/') {
        Some(index) => rest.split_at(index),
        None => (rest, "/"),
    };
    let (_trailers_writer, trailers) = wit_future::new(|| Ok(None));
    let (request, _sent) = Request::new(Fields::new(), None, trailers, None);
    let scheme = if scheme == "https" { Scheme::Https } else { Scheme::Http };
    request.set_scheme(Some(&scheme)).map_err(|()| "bad scheme")?;
    request.set_authority(Some(authority)).map_err(|()| "bad authority")?;
    request.set_path_with_query(Some(path)).map_err(|()| "bad path")?;
    match wasi::http::client::send(request).await {
        Ok(response) => Ok(format!("status {}", response.get_status_code())),
        Err(ErrorCode::HttpRequestDenied) => Err("http request denied".to_string()),
        Err(error) => Err(format!("{error:?}")),
    }
}

/// Runs `args.program` and answers with how it ended and what it wrote.
async fn run(args: &Value) -> Result<String, String> {
    use aw::host::process::{Command, ExitStatus, spawn};
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect()
    };
    let command = Command {
        program: args["program"].as_str().unwrap_or_default().to_string(),
        args: strings(&args["args"]),
        cwd: args["cwd"].as_str().map(str::to_string),
        env: args["env"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_string()))
            .collect(),
    };
    let (mut input, stdin) = wit_stream::new::<u8>();
    let child = spawn(&command, stdin).map_err(|error| format!("{error:?}"))?;
    input
        .write_all(args["stdin"].as_str().unwrap_or_default().as_bytes().to_vec())
        .await;
    drop(input);
    let read = async |stream: Option<wit_bindgen::StreamReader<u8>>| {
        let mut all = Vec::new();
        if let Some(mut stream) = stream {
            loop {
                let (result, bytes) = stream.read(Vec::with_capacity(4096)).await;
                all.extend(bytes);
                if !matches!(result, wit_bindgen::StreamResult::Complete(_)) {
                    break;
                }
            }
        }
        all
    };
    // Waiting alongside the reads starts the deadline, which kills a program
    // that never closes its output.
    let (stdout, stderr, status) = futures::join!(read(child.take_stdout()), read(child.take_stderr()), child.wait());
    let output = [stdout, stderr].concat();
    let status = match status {
        ExitStatus::Exited(code) => format!("exit {code}"),
        ExitStatus::Killed => "killed".to_string(),
        ExitStatus::TimedOut(ms) => format!("timed out after {ms} ms"),
    };
    Ok(format!("{status}: {}", String::from_utf8_lossy(&output).trim_end()))
}
