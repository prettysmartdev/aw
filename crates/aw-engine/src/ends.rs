//! What answers a call that runs off the end of a stack.

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::bindings::types::{
    CheckRequest, Decision, Event, HookError, Message, ModelEvent, ModelInfo, Question, Request, ToolCall, ToolResult,
    ToolSpec,
};

/// Answers calls that reach the end of a stack: a middleware hook calls the
/// next hook and there is none, or a hook calls a kind no hook implements.
///
/// Every method has the kind's terminal default, as the manifest
/// documentation lists them; a session uses [`TerminalDefaults`]. The hook
/// test harness supplies its own ends to script and record a hook's
/// neighbours.
pub trait StackEnds: Send + Sync + 'static {
    /// `input.next`: no more input.
    fn next(self: Arc<Self>) -> BoxFuture<'static, Result<Option<Message>, HookError>> {
        Box::pin(async { Ok(None) })
    }

    /// `input.take-waiting`: nothing waits. Not a turn boundary.
    fn take_waiting(self: Arc<Self>) -> BoxFuture<'static, Result<Vec<Message>, HookError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// `input.waiting`: never completes, since nothing ever waits. Not a
    /// turn boundary.
    fn waiting(self: Arc<Self>) -> BoxFuture<'static, Result<(), HookError>> {
        Box::pin(std::future::pending())
    }

    /// `context.prepare`: the request unchanged.
    fn prepare(self: Arc<Self>, request: Request) -> BoxFuture<'static, Result<Request, HookError>> {
        Box::pin(async { Ok(request) })
    }

    /// `model.complete`: unsupported, as the stream's error event. The
    /// events are streamed to the caller.
    fn complete(self: Arc<Self>, _request: Request) -> BoxFuture<'static, Vec<ModelEvent>> {
        Box::pin(async { vec![ModelEvent::Error(HookError::Unsupported)] })
    }

    /// `model.models`: unsupported.
    fn models(self: Arc<Self>) -> BoxFuture<'static, Result<Vec<ModelInfo>, HookError>> {
        Box::pin(async { Err(HookError::Unsupported) })
    }

    /// `tools.list`: no tools.
    fn list(self: Arc<Self>) -> BoxFuture<'static, Result<Vec<ToolSpec>, HookError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// `tools.call`: refused, since no hook has the tool. A call reaches
    /// here only after the host's gating (or as a middleware's in-flight
    /// call passed down), so the end itself runs nothing.
    ///
    /// The end reports no progress: the caller gets an empty progress
    /// stream, and this answer as the call's result future.
    fn call(self: Arc<Self>, call: ToolCall) -> BoxFuture<'static, Result<ToolResult, HookError>> {
        Box::pin(async move { Err(unknown_tool(&call)) })
    }

    /// `gate.check`: denied. With no gate configured the host asks the end
    /// about every tool call, so every call is refused.
    fn check(self: Arc<Self>, _request: CheckRequest) -> BoxFuture<'static, Result<Decision, HookError>> {
        Box::pin(async { Ok(Decision::Deny("no gate allowed the call".to_string())) })
    }

    /// `prompt.ask`: unsupported.
    fn ask(self: Arc<Self>, _question: Question) -> BoxFuture<'static, Result<String, HookError>> {
        Box::pin(async { Err(HookError::Unsupported) })
    }

    /// Whether [`render`](Self::render) is given the events of the stream.
    /// The terminal default shows nothing, so it is not: the host reads
    /// the caller's stream to its end without keeping any of it, however
    /// long it is, and calls `render` with no events. Ends that say `true`
    /// get the events when they weigh at most 64 MiB together; a longer
    /// stream fails the caller's `render` and the ends are not called.
    fn keeps_rendered(&self) -> bool {
        false
    }

    /// `output.render`: nothing shown. The caller's stream is read to its
    /// end first. `events` is empty unless
    /// [`keeps_rendered`](Self::keeps_rendered).
    fn render(self: Arc<Self>, _events: Vec<ModelEvent>) -> BoxFuture<'static, Result<(), HookError>> {
        Box::pin(async { Ok(()) })
    }

    /// `output.notify`: nothing shown.
    fn notify(self: Arc<Self>, _event: Event) -> BoxFuture<'static, Result<(), HookError>> {
        Box::pin(async { Ok(()) })
    }
}

/// The error a call to a tool no hook has ends with.
pub(crate) fn unknown_tool(call: &ToolCall) -> HookError {
    HookError::InvalidInput(format!("no tools hook has a tool named `{}`", call.name))
}

/// The terminal default of every kind.
#[derive(Debug, Clone, Copy, Default)]
pub struct TerminalDefaults;

impl StackEnds for TerminalDefaults {}
