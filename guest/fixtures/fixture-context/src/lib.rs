//! Test fixture: a context middleware.
//!
//! It appends its `tag` config to the request's system prompt before passing
//! the request down, so stack order shows in the final system prompt. With
//! `summarize = true` it first asks its model stack for a completion and
//! appends `summary: <text>`, which shows which stack `uses` bound. With a
//! `status` config it shows that text as `status_lines` status lines (one
//! by default) and reports a denial as its error.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/context",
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

    use super::Context;
    export!(Context);
}

use bindings::*;

use aw::hooks::types::{HookError, ModelEvent, Request};
use aw::hooks::{context, model};
use aw::host::{log, status};

struct Context;

impl exports::aw::hooks::context::Guest for Context {
    async fn prepare(mut req: Request) -> Result<Request, HookError> {
        if let Some(tag) = config("tag") {
            req.system.push(tag);
        }
        if config("summarize").as_deref() == Some("true") {
            let summary = summarize(req.clone()).await?;
            req.system.push(format!("summary: {summary}"));
        }
        if let Some(text) = config("status") {
            show_status(&text)?;
        }
        log::log(log::Level::Info, "prepared request", r#"{"fixture":"context"}"#);
        context::prepare(req).await
    }
}

async fn summarize(req: Request) -> Result<String, HookError> {
    let mut events = model::complete(req).await;
    let mut text = String::new();
    while let Some(event) = events.next().await {
        if let ModelEvent::TextDelta(delta) = event {
            text.push_str(&delta);
        }
    }
    Ok(text)
}

fn show_status(text: &str) -> Result<(), HookError> {
    let count = config("status_lines").and_then(|n| n.parse().ok()).unwrap_or(1);
    let line = vec![status::Span {
        text: text.to_string(),
        color: status::Color::Accent,
        bold: true,
    }];
    status::set(&vec![line; count]).map_err(|status::Error::Denied(message)| HookError::Denied(message))
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}
