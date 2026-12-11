//! Test fixture: a context middleware.
//!
//! It appends its `tag` config to the request's system prompt before passing
//! the request down, so stack order shows in the final system prompt. With
//! `summarize = true` it first asks its model stack for a completion and
//! appends `summary: <text>`, which shows which stack `uses` bound.

wit_bindgen::generate!({
    world: "fixture",
    inline: "
        package fixture:context;
        world fixture {
            include aw:hooks/context-middleware@0.1.0;
            import aw:hooks/model@0.1.0;
        }
    ",
    path: ["../../../wit/deps/config.wit", "../../../wit/aw-host", "../../../wit/aw-hooks"],
    generate_all,
});

use aw::hooks::types::{HookError, ModelEvent, Request};
use aw::hooks::{context, model};
use aw::host::log;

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
        log::log(log::Level::Info, "prepared request", r#"{"fixture":"context"}"#);
        context::prepare(req).await
    }
}

async fn summarize(req: Request) -> Result<String, HookError> {
    let mut events = model::complete(req).await?;
    let mut text = String::new();
    while let Some(event) = events.next().await {
        if let ModelEvent::TextDelta(delta) = event {
            text.push_str(&delta);
        }
    }
    Ok(text)
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}

export!(Context);
