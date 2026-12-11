//! Test fixture: a tools hook whose tools exercise capabilities, so host tests
//! can check what a grant allows and what deny-by-default refuses.
//!
//! Tools: `read_file {path}`, `write_file {path, content}`, `env {name}` and
//! `http_get {url}`. Each answers with what happened; failures are results
//! with `is-error` set, never traps.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "fixture",
        inline: "
            package fixture:sandbox;
            world fixture {
                include aw:hooks/tools-hook@0.1.0;
                import wasi:http/client@0.3.0;
            }
        ",
        path: [
            "../../../wit/deps/clocks.wit",
            "../../../wit/deps/random.wit",
            "../../../wit/deps/filesystem.wit",
            "../../../wit/deps/sockets.wit",
            "../../../wit/deps/cli.wit",
            "../../../wit/deps/http.wit",
            "../../../wit/deps/config.wit",
            "../../../wit/aw-host",
            "../../../wit/aw-hooks",
        ],
        generate_all,
    });

    use super::Sandbox;
    export!(Sandbox);
}

use bindings::*;

use aw::hooks::types::{CallOutcome, HookError, ToolCall, ToolResult, ToolSpec};
use serde_json::Value;
use wasi::http::types::{ErrorCode, Fields, Request, Scheme};

struct Sandbox;

impl exports::aw::hooks::tools::Guest for Sandbox {
    async fn list() -> Result<Vec<ToolSpec>, HookError> {
        Ok(["read_file", "write_file", "env", "http_get"]
            .into_iter()
            .map(|name| ToolSpec {
                name: name.to_string(),
                description: format!("Fixture tool {name}."),
                input_schema: r#"{"type":"object"}"#.to_string(),
            })
            .collect())
    }

    async fn call(call: ToolCall) -> Result<CallOutcome, HookError> {
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
        let arg = |name: &str| args[name].as_str().unwrap_or_default().to_string();
        let outcome = match call.name.as_str() {
            "read_file" => std::fs::read_to_string(arg("path")).map_err(|e| e.to_string()),
            "write_file" => std::fs::write(arg("path"), arg("content"))
                .map(|()| "written".to_string())
                .map_err(|e| e.to_string()),
            "env" => std::env::var(arg("name")).map_err(|e| e.to_string()),
            "http_get" => http_get(&arg("url")).await,
            _ => return Ok(CallOutcome::NotMine),
        };
        let (content, is_error) = match outcome {
            Ok(content) => (content, false),
            Err(error) => (error, true),
        };
        Ok(CallOutcome::Handled(ToolResult {
            call_id: call.id,
            content,
            is_error,
        }))
    }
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
