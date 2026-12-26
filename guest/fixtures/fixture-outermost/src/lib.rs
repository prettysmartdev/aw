//! Test fixture: a middleware of the `model` and `tools` stacks that passes
//! every call on and asks, with `#[aw::hook(outermost)]` on both blocks, to
//! stand above the other hooks of both.
//!
//! Unlike most fixtures it is built with aw-sdk, on purpose: it tests that
//! what the attribute declares on each block reaches the host as one list.

use aw::prelude::*;

/// The hook, which takes no config.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Outermost {}

#[aw::hook(outermost)]
impl aw::Model for Outermost {
    async fn complete(&self, req: Request, next: &Next<Self>) -> aw::Result<Events> {
        Ok(next.complete(req).await)
    }
}

#[aw::hook(outermost)]
impl aw::Tools for Outermost {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        next.list().await
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        next.call(call).await
    }
}
