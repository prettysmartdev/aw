//! Calling hooks directly, outside a driver's loop.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aw_data::HookKind;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::bindings::types::{
    CheckRequest, CommandSpec, Decision, Event, HookError, Message, ModelEvent, ModelInfo, Outcome, Question, Request,
    ToolCall, ToolProgress, ToolResult, ToolSpec,
};
use crate::commands::{CommandError, CommandInfo};
use crate::error::{EngineError, HookFailure};
use crate::graph::{self, Bridged, HookHandle};
use crate::host::EndProcesses;
use crate::sandbox::Services;
use crate::session::SessionEvent;
use crate::wit;

/// A started session whose hooks are called directly; see
/// [`Session::start`](crate::Session::start). Dropping it stops the hooks.
pub struct LiveHooks {
    handles: BTreeMap<String, HookHandle>,
    tasks: JoinSet<()>,
    events: crate::events::EventReceiver,
    aborts: mpsc::UnboundedReceiver<EngineError>,
    session_dir: PathBuf,
    _processes: EndProcesses,
    services: Arc<Services>,
}

/// One running hook. Each method calls the hook's export of that name; a
/// hook that does not export that kind fails the call with a trap. Cheap to
/// clone.
#[derive(Clone)]
pub struct LiveHook {
    handle: HookHandle,
}

/// The result of a direct call: the hook's own answer, or how it failed.
pub type HookCall<T> = Result<Result<T, HookError>, HookFailure>;

impl LiveHooks {
    pub(crate) fn new(
        handles: BTreeMap<String, HookHandle>,
        tasks: JoinSet<()>,
        events: crate::events::EventReceiver,
        aborts: mpsc::UnboundedReceiver<EngineError>,
        session_dir: PathBuf,
        services: Arc<Services>,
    ) -> Self {
        Self {
            handles,
            tasks,
            events,
            aborts,
            session_dir,
            _processes: services.processes.end_on_drop(),
            services,
        }
    }

    /// The conversation as it is now.
    pub fn conversation(&self) -> Vec<Message> {
        self.services.conversation.snapshot()
    }

    /// The status lines `hook` shows now.
    pub fn status(&self, hook: &str) -> Vec<crate::StatusLine> {
        self.services.status.lines_of(hook)
    }

    /// The hook named `name`.
    pub fn hook(&self, name: &str) -> Option<LiveHook> {
        self.handles.get(name).cloned().map(LiveHook::new)
    }

    /// The events that happened since the last call.
    pub fn take_events(&mut self) -> Vec<SessionEvent> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    /// An error that would have ended a running session, if one happened.
    pub fn take_abort(&mut self) -> Option<EngineError> {
        self.aborts.try_recv().ok()
    }

    /// The session's directory: hook state and the conversation.
    pub fn session_dir(&self) -> &Path {
        &self.session_dir
    }

    /// Runs `line` as if the user typed it: `Ok(None)` when it is no
    /// command. What it changes applies at the next [`end_turn`](Self::end_turn).
    pub async fn command(&self, line: &str) -> Result<Option<Outcome>, CommandError> {
        self.services.registry.run(line, "", &self.services.events).await
    }

    /// Every command the user can run now.
    pub async fn commands(&self) -> Vec<CommandInfo> {
        self.services.registry.list("").await
    }

    /// Ends a turn, as the driver's call to the input stack returning
    /// does: hooks whose settings changed are re-created.
    pub async fn end_turn(&self) {
        // No driver runs here, so no config is left to hand to one.
        let _ = crate::commands::end_turn(&self.services).await;
    }

    /// The session's settings, with every value set so far.
    pub fn settings(&self) -> aw_data::Settings {
        self.services.registry.settings()
    }

    /// Stops every hook.
    pub async fn stop(mut self) {
        self.tasks.shutdown().await;
    }
}

impl LiveHook {
    pub(crate) fn new(handle: HookHandle) -> Self {
        Self { handle }
    }

    async fn call<P, T>(&self, kind: HookKind, function: &'static str, params: P) -> HookCall<T>
    where
        P: wasmtime::component::ComponentNamedList + wasmtime::component::Lower + Send + Sync + 'static,
        T: wasmtime::component::ComponentType + wasmtime::component::Lift + Send + Sync + 'static,
    {
        self.handle
            .call::<P, (Result<T, HookError>,)>(&wit::interface(kind), function, params)
            .await
            .map(|(result,)| result)
    }

    /// `commands.list`.
    pub async fn command_specs(&self) -> HookCall<Vec<CommandSpec>> {
        self.handle
            .call::<(), (Result<Vec<CommandSpec>, HookError>,)>(&wit::commands_interface(), "list", ())
            .await
            .map(|(result,)| result)
    }

    /// `commands.invoke`.
    pub async fn invoke(&self, name: &str, args: &str) -> HookCall<Outcome> {
        self.handle
            .call::<(String, String), (Result<Outcome, HookError>,)>(
                &wit::commands_interface(),
                "invoke",
                (name.to_string(), args.to_string()),
            )
            .await
            .map(|(result,)| result)
    }

    /// `driver.run`.
    pub async fn run(&self) -> HookCall<()> {
        self.call(HookKind::Driver, "run", ()).await
    }

    /// `input.next`.
    pub async fn next(&self) -> HookCall<Option<Message>> {
        self.call(HookKind::Input, "next", ()).await
    }

    /// `input.take-waiting`; an input hook built against `aw:hooks@0.1.0`
    /// answers with nothing, as the graph answers for it.
    pub async fn take_waiting(&self) -> HookCall<Vec<Message>> {
        let interface = wit::interface(HookKind::Input);
        let called = self
            .handle
            .call_if_exported::<(), (Result<Vec<Message>, HookError>,)>(&interface, "take-waiting", (), false)
            .await?;
        Ok(called.map_or_else(|| Ok(Vec::new()), |(result,)| result))
    }

    /// `input.waiting`. It may never complete: drop it to stop waiting.
    pub async fn waiting(&self) -> HookCall<()> {
        let interface = wit::interface(HookKind::Input);
        let called = self
            .handle
            .call_if_exported::<(), (Result<(), HookError>,)>(&interface, "waiting", (), true)
            .await?;
        match called {
            Some((result,)) => Ok(result),
            None => std::future::pending().await,
        }
    }

    /// `context.prepare`.
    pub async fn prepare(&self, request: Request) -> HookCall<Request> {
        self.call(HookKind::Context, "prepare", (request,)).await
    }

    /// `model.complete`, with every event of the stream; a failed
    /// completion ends with its error event. The events are kept while
    /// they weigh at most 64 MiB together: a longer stream is not read
    /// further, and ends here with an error event saying so.
    pub async fn complete(&self, request: Request) -> Result<Vec<ModelEvent>, HookFailure> {
        let events = graph::complete(&self.handle, wit::interface(HookKind::Model), request).await?;
        match events.collect_within(graph::MAX_COLLECTED).await {
            Ok(events) => Ok(events),
            Err((mut events, too_much)) => {
                events.push(ModelEvent::Error(too_much.error()));
                Ok(events)
            }
        }
    }

    /// `model.models`.
    pub async fn models(&self) -> HookCall<Vec<ModelInfo>> {
        self.call(HookKind::Model, "models", ()).await
    }

    /// `tools.list`.
    pub async fn list(&self) -> HookCall<Vec<ToolSpec>> {
        self.call(HookKind::Tools, "list", ()).await
    }

    /// `tools.call`, made by the host itself: the hook may pass the call
    /// down its tools stack ungated, as it may a call the gates allowed.
    pub async fn call_tool(&self, call: ToolCall) -> HookCall<ToolResult> {
        graph::call_tool(&self.handle, call).await
    }

    /// `tools.call`, as [`call_tool`](Self::call_tool) makes it, handed to
    /// the hook now: the call runs while its progress and result are read
    /// from what is returned, and is cancelled when that is dropped.
    pub fn start_tool(&self, call: ToolCall) -> RunningTool {
        RunningTool(graph::start_tool(&self.handle, call))
    }

    /// `gate.check`.
    pub async fn check(&self, request: CheckRequest) -> HookCall<Decision> {
        self.call(HookKind::Gate, "check", (request,)).await
    }

    /// `prompt.ask`.
    pub async fn ask(&self, question: Question) -> HookCall<String> {
        self.call(HookKind::Prompt, "ask", (question,)).await
    }

    /// `output.render`, with `events` as the stream.
    pub async fn render(&self, events: Vec<ModelEvent>) -> HookCall<()> {
        graph::render(
            &self.handle,
            wit::interface(HookKind::Output),
            Bridged::from_items(events),
        )
        .await
    }

    /// `output.notify`.
    /// A hook built against `aw:hooks@0.1.0` is never sent a tool call's
    /// progress: the call is answered as shown without reaching it.
    pub async fn notify(&self, event: Event) -> HookCall<()> {
        graph::notify(&self.handle, event).await
    }
}

/// A `tools.call` the host made and that may still run. Dropping it
/// cancels the call: the hook is told, and the child processes the call
/// started are killed, including any it retains during cleanup.
pub struct RunningTool(graph::Running);

impl RunningTool {
    /// The next progress the call reports, as it crosses out of the hook:
    /// cut to the bounds of one item. `None` once the call reports no
    /// more, which is no later than its result is known.
    pub async fn progress(&mut self) -> Option<ToolProgress> {
        self.0.progress.next().await
    }

    /// Waits for the call's result. Progress not read by then is dropped.
    pub async fn result(self) -> HookCall<ToolResult> {
        let graph::Running { progress, outcome, .. } = self.0;
        drop(progress);
        outcome.await
    }
}
