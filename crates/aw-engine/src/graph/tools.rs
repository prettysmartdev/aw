//! The host's route for `tools.call` (`security.md` rule 9).
//!
//! Every call that enters the tools stack is checked by the gates, which
//! the host calls itself; no hook, the driver included, is trusted to ask
//! them. The host judges nothing about a call: it refuses only what the
//! rule names (a hook that may not call tools, a tool the stack does not
//! list, a gate's rewrite to another tool) and otherwise does what the
//! gates decide.
//!
//! A tools hook's call to the next tools hook passes ungated only when it
//! is a call the host forwarded into that hook and still has in flight,
//! unchanged: middleware passing the call it was given down the stack.
//! Every other call it makes is gated with the hook as `origin`, so the
//! gates run once per call, not once per layer.
//!
//! A call answers with a stream of its progress and a future of its result
//! ([`Running`]). The gating runs before either exists: a refused call has
//! an empty stream and a future already settled with `denied`. A call is in
//! flight in the hook it was forwarded into until its future settles. The
//! progress goes up hook by hook, each item cut to its bounds on the way,
//! and the host reads nothing in it.
//!
//! # Cancelling
//!
//! A call nobody waits for any more is cancelled: the caller dropped both
//! the stream and the future (dropping the stream alone only means nobody
//! shows the progress). Wasmtime cannot cancel the guest's task, so the
//! host ends the call from outside, in two steps:
//!
//! 1. It tells the hook: every write to the progress stream is answered
//!    `dropped` from then on, also the zero-length write a hook keeps
//!    pending to learn of it. A hook that then drops its work lets go of
//!    its child processes, which the host kills as it always does, and of
//!    the calls it made further down, which are cancelled the same way.
//!    Those calls are cancelled at once in any case, since nothing waits
//!    for them either.
//! 2. After [`CANCEL_GRACE`] the host kills any child the cancelled call
//!    still holds. Settling during cleanup does not exempt a retained child.
//!    Other groups, including servers started during tools.list, are untouched.
//!
//! A hook built against `aw:hooks@0.1.0` cannot be told, so its call's
//! child processes are killed at once.
//!
//! # Reporting the driver's calls
//!
//! The host tells the output stack when each call of the driver's that the
//! gates allowed starts and finishes, and times it ([`lifecycle`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use aw_data::{HookKind, LogLevel, ResolvedHook};
use futures::FutureExt;
use futures::channel::mpsc;
use futures::future::BoxFuture;
use wasmtime::component::{Accessor, FutureReader, Instance, LinkerInstance, StreamReader, TypedFunc};

use super::actor::export;
use super::bridge::{Bridged, channel, into_future, into_stream, relay_progress, settle};
use super::{HookHandle, Route, Target, failed, names, notify};
use crate::bindings::types::{
    CheckRequest, Decision, Event, HookError, ToolActivity, ToolCall, ToolProgress, ToolRefusal, ToolResult, ToolSpec,
};
use crate::calls::{CallGroup, Cancelled, Canceller, Forwarded, Listening, Stop, stop};
use crate::ends::StackEnds;
use crate::error::HookFailure;
use crate::host::LogRecord;
use crate::host::log::HOST;
use crate::host::text::{Keep, sanitize};
use crate::sandbox::{HookCtx, Services};
use crate::session::describe;
use crate::wit::{self, Contract};

mod lifecycle;

pub(super) use lifecycle::{Lifecycle, Reporter};

/// How long a hook has to end a cancelled call itself before the host
/// kills the child processes the call started. Long enough for a hook to
/// see the cancellation and drop its work (under a millisecond in
/// practice), short enough that a process is dead well within a second of
/// the cancellation even through a stack of hooks that ignore it.
pub(crate) const CANCEL_GRACE: Duration = Duration::from_millis(250);

/// What a tool call's result future settles with.
type ToolOutcome = Result<ToolResult, HookError>;

/// A tool call the host started or answered: its progress while it runs,
/// and its result. Dropping both cancels the call.
pub(crate) struct Running {
    /// Ends no later than `outcome` resolves.
    pub(crate) progress: Bridged<ToolProgress>,
    /// The hook's own answer, or how the hook failed.
    pub(crate) outcome: BoxFuture<'static, Result<ToolOutcome, HookFailure>>,
    /// Cancels the call; none for a call that was answered at once.
    canceller: Option<Arc<Canceller>>,
}

impl Running {
    /// A call answered without running anything further: no progress, and
    /// the outcome already known.
    fn settled(outcome: ToolOutcome) -> Self {
        Self {
            progress: Bridged::from_items(Vec::new()),
            outcome: std::future::ready(Ok(outcome)).boxed(),
            canceller: None,
        }
    }

    /// The call's result, as the hook that made the call sees it, without
    /// its progress: a failed hook is a failed call.
    async fn result(self) -> ToolOutcome {
        let Self { progress, outcome, .. } = self;
        drop(progress);
        outcome.await.unwrap_or_else(|failure| Err(failed(&failure)))
    }
}

/// The call into the calling hook during which it calls a tool: what a
/// cancellation of that call must reach.
struct Within {
    group: Option<CallGroup>,
}

impl Within {
    /// The call whose code runs now in `accessor`'s store. Ask before
    /// anything is awaited: afterwards another call's code may run.
    fn now(accessor: &Accessor<HookCtx>) -> Self {
        Self {
            group: accessor.with(|mut store| store.data_mut().calls.current()),
        }
    }

    /// Records `running` as made by the call, so cancelling the call
    /// cancels `running` too.
    fn track(&self, running: &Running) {
        if let (Some(group), Some(canceller)) = (&self.group, &running.canceller) {
            group.track_call(canceller);
        }
    }
}

/// The hook calling `tools.call` through a route, as the gating needs it.
pub(super) struct Caller {
    name: String,
    /// The driver: its calls carry no `origin`, and it reports its own
    /// refusals.
    driver: bool,
    /// Joins `tools`: a middleware, which may pass down its in-flight calls.
    joins_tools: bool,
    /// Refused every `tools.call` outright.
    barred: bool,
    /// Writes a record to the session's log.
    log: Arc<dyn Fn(LogRecord) + Send + Sync>,
    /// Set for the driver: the host reports its calls' runs.
    lifecycle: Option<Arc<Lifecycle>>,
}

impl Caller {
    /// `lifecycle` is the driver's, shared with its `output` route; `None`
    /// for every other hook.
    pub(super) fn of(hook: &ResolvedHook, services: Arc<Services>, lifecycle: Option<Arc<Lifecycle>>) -> Self {
        Self {
            name: hook.name.clone(),
            driver: hook.joins(HookKind::Driver),
            joins_tools: hook.joins(HookKind::Tools),
            barred: barred(hook),
            log: Arc::new(move |record| services.log.write(record)),
            lifecycle,
        }
    }
}

/// Whether `hook` is refused every `tools.call` outright: it joins `gate`,
/// `prompt` or `output` and not `tools`, so a gate cannot run what it
/// judges and a hook that shows or asks cannot act.
pub(super) fn barred(hook: &ResolvedHook) -> bool {
    !hook.joins(HookKind::Tools)
        && [HookKind::Gate, HookKind::Prompt, HookKind::Output]
            .into_iter()
            .any(|kind| hook.joins(kind))
}

/// Why the host did not forward a call: the error the caller gets, and
/// the reason shown to the user, naming the calling hook.
struct Refused {
    error: HookError,
    shown: String,
}

impl Refused {
    /// The caller may not call tools at all.
    fn barred(hook: &str) -> Self {
        let reason = format!("hook `{hook}` may not call tools");
        Self {
            error: HookError::Denied(reason.clone()),
            shown: reason,
        }
    }

    /// The call was refused, or failed before any tool ran, with `error`.
    fn call(hook: &str, call: &ToolCall, error: HookError) -> Self {
        Self {
            shown: format!("hook `{hook}` called `{}`: {}", call.name, describe(&error)),
            error,
        }
    }
}

/// The tools a hook sees of its tools stack, each name once.
struct Listed {
    tools: Vec<ToolSpec>,
    /// By name, why calls to a tool are refused: a hook above the one
    /// that has the name lists it too, and would take the calls.
    refused: BTreeMap<String, String>,
}

/// The reason a call to a tool the stack does not list is refused with.
pub(crate) fn unlisted(call: &ToolCall) -> String {
    format!("there is no tool named `{}`", call.name)
}

/// The reason a gate's `allow` that names another tool is refused with.
pub(crate) const RETARGETED: &str = "the gate rewrote the call to another tool";

impl Route {
    /// Defines `tools.call` through the host's gating, as a hook of
    /// `contract` imports it.
    pub(super) fn tool_call(
        &self,
        instance: &mut LinkerInstance<'_, HookCtx>,
        contract: Contract,
    ) -> wasmtime::Result<()> {
        let route = self.clone();
        match contract {
            Contract::Current => instance.func_wrap_concurrent("call", move |accessor, (call,): (ToolCall,)| {
                let route = route.clone();
                Box::pin(async move {
                    // Held until the call's future settles, so no step
                    // boundary falls while the call is still in flight.
                    let flight = match super::in_flight(accessor, &call) {
                        Ok(flight) => flight,
                        Err(refused) => {
                            let progress = into_stream(accessor, Bridged::from_items(Vec::new()), ())?;
                            let outcome = into_future(accessor, async move { Err(refused) })?;
                            return Ok(((progress, outcome),));
                        }
                    };
                    let held = Arc::clone(&route.calls).read_owned().await;
                    let within = Within::now(accessor);
                    let Running { progress, outcome, .. } = route.run_tool(call, &within).await;
                    let progress = into_stream(accessor, progress, ())?;
                    let outcome = into_future(accessor, async move {
                        let result = outcome.await.unwrap_or_else(|failure| Err(failed(&failure)));
                        drop((held, flight));
                        result
                    })?;
                    Ok(((progress, outcome),))
                })
            }),
            // `aw:hooks@0.1.0`: the call returns its result, so the host
            // waits for it here and the progress is dropped unread.
            Contract::Adapted => instance.func_wrap_concurrent("call", move |accessor, (call,): (ToolCall,)| {
                let route = route.clone();
                Box::pin(async move {
                    let _flight = match super::in_flight(accessor, &call) {
                        Ok(flight) => flight,
                        Err(refused) => return Ok((Err(refused),)),
                    };
                    let _call = route.calls.read().await;
                    let within = Within::now(accessor);
                    let running = route.run_tool(call, &within).await;
                    Ok((running.result().await,))
                })
            }),
        }
    }

    /// Starts `call` if the gates allow it, else answers it refused. The
    /// gating is over before anything of a call is handed out.
    async fn run_tool(&self, call: ToolCall, within: &Within) -> Running {
        let Some(caller) = self.caller.clone() else {
            // Only `tools` routes are linked through here, and each has
            // its caller; refuse rather than run a call ungated.
            return Running::settled(Err(HookError::Denied(Refused::barred(&self.hook).shown)));
        };
        if caller.joins_tools && within.group.as_ref().is_some_and(|group| group.pass(&call)) {
            return forward(self.target(), call, within).await;
        }
        // A decision that comes after the driver's turn ended starts nothing.
        let check = self.gate(&caller, &call);
        let Some(decision) = Lifecycle::in_turn(caller.lifecycle.as_deref(), check).await else {
            return Running::settled(Ok(lifecycle::interrupted(&call.id)));
        };
        match decision {
            Ok(allowed) => match caller
                .lifecycle
                .as_ref()
                .filter(|lifecycle| !lifecycle.reported_by_driver(&allowed.id))
            {
                Some(lifecycle) => {
                    let reporter = Reporter::new(
                        Arc::clone(&self.routes),
                        Arc::clone(&self.ends),
                        Some(caller.name.clone()),
                    );
                    let target = self.target();
                    lifecycle::run_reported(lifecycle, reporter, allowed, |call| forward(target, call, within)).await
                }
                None => forward(self.target(), allowed, within).await,
            },
            Err(refused) => {
                if !caller.driver {
                    self.report(&caller, &call, refused.shown).await;
                }
                Running::settled(Err(refused.error))
            }
        }
    }

    /// The call to forward, as the gates allowed it, or why not.
    async fn gate(&self, caller: &Caller, call: &ToolCall) -> Result<ToolCall, Refused> {
        if caller.barred {
            return Err(Refused::barred(&caller.name));
        }
        let refused = |error| Refused::call(&caller.name, call, error);
        let listed = list(self.target()).await.map_err(refused)?;
        let listed = self.unique(listed).await.map_err(refused)?;
        if let Some(reason) = listed.refused.get(&call.name) {
            return Err(refused(HookError::Denied(reason.clone())));
        }
        let Some(spec) = listed.tools.into_iter().find(|spec| spec.name == call.name) else {
            return Err(refused(HookError::Denied(unlisted(call))));
        };
        let request = CheckRequest {
            call: call.clone(),
            spec: Some(spec),
            origin: (!caller.driver).then(|| caller.name.clone()),
            ext: Vec::new(),
        };
        let gate = self.routes.gate(&caller.name);
        match check(gate, &self.ends, request).await.map_err(refused)? {
            Decision::Deny(reason) => Err(refused(HookError::Denied(reason))),
            Decision::Allow(allowed) if allowed.name != call.name => {
                Err(refused(HookError::Denied(RETARGETED.to_string())))
            }
            Decision::Allow(allowed) => Ok(ToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                arguments: allowed.arguments,
            }),
        }
    }

    /// Defines `tools.list`. Listing runs nothing, so it is not gated. A
    /// tools hook gets the list of the hooks below it as they give it,
    /// which is what the host's own check of the names reads; any other
    /// hook gets the stack's list with each name once ([`names`]).
    pub(super) fn list(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        if self.caller.as_ref().is_none_or(|caller| caller.joins_tools) {
            return self.forward(instance, "list", |ends, ()| ends.list());
        }
        let route = self.clone();
        instance.func_wrap_concurrent("list", move |accessor, (): ()| {
            let route = route.clone();
            Box::pin(async move {
                let _flight = match super::in_flight(accessor, &()) {
                    Ok(flight) => flight,
                    Err(refused) => return Ok((Err(refused),)),
                };
                let _call = route.calls.read().await;
                let listed = match list(route.target()).await {
                    Ok(listed) => route.unique(listed).await.map(|listed| listed.tools),
                    Err(error) => Err(error),
                };
                Ok((listed,))
            })
        })
    }

    /// `listed`, the tools this route's hook sees, with each name once. A
    /// name listed more than once stays with the hook that has it; the
    /// other entries are dropped and the log is told once ([`names`]).
    async fn unique(&self, listed: Vec<ToolSpec>) -> Result<Listed, HookError> {
        if names::repeated(&listed).is_empty() {
            return Ok(Listed {
                tools: listed,
                refused: BTreeMap::new(),
            });
        }
        let Some((stack, hooks)) = self.routes.view(&self.hook) else {
            // No hook answers: the end of the stack repeats itself.
            let (tools, _) = names::settle(listed, &[], |_| None);
            return Ok(Listed {
                tools,
                refused: BTreeMap::new(),
            });
        };
        let below = Arc::clone(&self.ends).list().await.unwrap_or_default();
        let list_at = |index: usize| list(Target::Hook(hooks[index].clone()));
        let own = names::attribute(hooks.len(), list_at, below).await?;
        let name_of = |place: usize| hooks[place].hook().name.clone();
        let (tools, settled) = names::settle(listed, &own, |tool| {
            let owner = self.routes.owner(&stack, tool)?;
            hooks.iter().position(|hook| hook.hook().name == owner)
        });
        let mut refused = BTreeMap::new();
        for name in settled {
            let tool = sanitize(&name.tool, Keep::Plain);
            let Some(owner) = name.owner else { continue };
            self.routes.own(&stack, &name.tool, name_of(owner));
            let taken = name.taken_by.map(|taker| {
                format!(
                    "the tool `{tool}` is hook `{}`'s, and hook `{}`, above it in the tools stack, now lists a tool of the same name; rename one of them or remove one of the hooks",
                    name_of(owner),
                    name_of(taker)
                )
            });
            if self.routes.warn_once(&stack, &name.tool)
                && let Some(caller) = &self.caller
            {
                let others: Vec<String> = name
                    .dropped
                    .iter()
                    .map(|place| format!("`{}`", name_of(*place)))
                    .collect();
                let message = match (&taken, others.is_empty()) {
                    (Some(taken), _) => format!("{taken}; calls to it are refused until then"),
                    (None, true) => format!(
                        "hook `{}` lists the tool `{tool}` more than once; one entry is used",
                        name_of(owner)
                    ),
                    (None, false) => format!(
                        "the tool `{tool}` is hook `{}`'s, and {} now list{} a tool of the same name; the later one is dropped: rename one of them or remove one of the hooks",
                        name_of(owner),
                        others.join(" and "),
                        if others.len() == 1 { "s" } else { "" }
                    ),
                };
                let mut record = LogRecord::new(LogLevel::Warn, HOST, message);
                record.fields.insert("tool".to_string(), tool.clone().into());
                record.fields.insert("hook".to_string(), name_of(owner).into());
                (caller.log)(record);
            }
            if let Some(taken) = taken {
                refused.insert(name.tool, taken);
            }
        }
        Ok(Listed { tools, refused })
    }

    /// Logs a refusal of a hook's call and shows it to the user through the
    /// head of the main output stack, as refused tool activity.
    async fn report(&self, caller: &Caller, call: &ToolCall, reason: String) {
        let mut record = LogRecord::new(LogLevel::Warn, HOST, format!("refused a tool call: {reason}"));
        record.fields.insert("hook".to_string(), caller.name.clone().into());
        record.fields.insert("tool".to_string(), call.name.clone().into());
        record.fields.insert("reason".to_string(), reason.clone().into());
        (caller.log)(record);
        let event = Event::Tool(ToolActivity::Refused(ToolRefusal {
            call: call.clone(),
            reason,
        }));
        match self.routes.output() {
            Some(output) => {
                let _ = notify(&output, event).await;
            }
            None => {
                let _ = Arc::clone(&self.ends).notify(event).await;
            }
        }
    }
}

/// Forwards `call` to `target`, the next hook of the tools stack or its end.
/// The end reports no progress: its answer is the whole call.
async fn forward(target: Target, call: ToolCall, within: &Within) -> Running {
    if within.group.as_ref().is_some_and(CallGroup::cancelled) {
        return Running::settled(Err(cancelled()));
    }
    match target {
        Target::End(ends) => Running::settled(ends.call(call).await),
        Target::Hook(hook) => {
            let running = start_tool(&hook, call);
            within.track(&running);
            running
        }
    }
}

/// Calls `tools.call` on `target` and waits for its result, without its
/// progress. Dropping the returned future cancels the call.
pub(crate) async fn call_tool(target: &HookHandle, call: ToolCall) -> Result<ToolOutcome, HookFailure> {
    let Running { progress, outcome, .. } = start_tool(target, call);
    drop(progress);
    outcome.await
}

/// Calls `tools.call` on `target`. The call is handed to the hook now and
/// runs whether or not the answer is polled; it is in flight there, so the
/// hook may pass it down ungated, until its result future settles or the
/// call is cancelled.
pub(crate) fn start_tool(target: &HookHandle, call: ToolCall) -> Running {
    let (canceller, cancelled) = Canceller::new();
    let listening = Listening::to(&canceller);
    let (sender, receiver) = channel();
    let (stop, stopped) = stop();
    let serving = Serving {
        canceller: Arc::clone(&canceller),
        stop,
        stopped: stopped.clone(),
        cancelled,
        sender,
    };
    let interface = target.named(&wit::interface(HookKind::Tools));
    let contract = target.contract();
    let reply = target.submit(move |accessor, instance| {
        Box::pin(async move {
            match contract {
                Contract::Current => serve(accessor, instance, &interface, call, serving).await,
                Contract::Adapted => serve_adapted(accessor, instance, &interface, call, serving).await,
            }
        })
    });
    let awaited = Arc::clone(&listening);
    Running {
        progress: Bridged::relayed(receiver, stopped, listening),
        outcome: async move {
            let _awaited = awaited;
            reply.await
        }
        .boxed(),
        canceller: Some(canceller),
    }
}

/// What serving one call in the target's store holds.
struct Serving {
    canceller: Arc<Canceller>,
    /// Dropped when the call is over or cancelled: ends the progress.
    stop: Stop,
    stopped: Cancelled,
    /// Fires when nobody waits for the call any more.
    cancelled: Cancelled,
    /// Where the call's progress goes.
    sender: mpsc::Sender<ToolProgress>,
}

/// The error of a call nobody waits for any more. Nobody sees it.
fn cancelled() -> HookError {
    HookError::Failed("the call was cancelled".to_string())
}

/// Makes the call in the target's store and waits for its future to
/// settle, or for the call to be cancelled.
async fn serve(
    accessor: &Accessor<HookCtx>,
    instance: Instance,
    interface: &str,
    call: ToolCall,
    serving: Serving,
) -> wasmtime::Result<ToolOutcome> {
    type Call = TypedFunc<(ToolCall,), ((StreamReader<ToolProgress>, FutureReader<ToolOutcome>),)>;
    let Serving {
        canceller,
        stop,
        stopped,
        mut cancelled,
        sender,
    } = serving;
    let func: Call = export(accessor, instance, interface, "call")?;
    let forwarded = call.clone();
    let staged = accessor.with(|mut store| func.start_call_concurrent(&mut store, (call,)))?;
    let in_flight = track(accessor, staged.group(), forwarded, stop, &canceller, CANCEL_GRACE)?;
    let returned = tokio::select! {
        biased;
        returned = func.finish_call_concurrent(accessor, staged) => Some(returned?),
        () = cancelled.fired() => None,
    };
    let Some(((progress, outcome),)) = returned else {
        // Cancelled before the hook handed out anything to tell it by.
        return Ok(Err(self::cancelled()));
    };
    relay_progress(accessor, progress, sender, stopped)?;
    let mut settled = settle(accessor, outcome, in_flight)?;
    tokio::select! {
        biased;
        outcome = &mut settled => {
            // A hook that drops its future unsettled answered nothing.
            return Ok(outcome.unwrap_or_else(|_| {
                Err(HookError::Failed(
                    "the tools hook ended the call without a result".to_string(),
                ))
            }));
        }
        () = cancelled.fired() => {}
    }
    // Cancellation has already stopped the stream and armed the fallback.
    // Allow cooperative work to finish under the same compute budget.
    let _ = tokio::time::timeout(CANCEL_GRACE, &mut settled).await;
    Ok(Err(self::cancelled()))
}

/// As [`serve`], for a target built against `aw:hooks@0.1.0`: its
/// `tools.call` returns the result, so the call has no progress, and a
/// cancellation cannot be told to it.
async fn serve_adapted(
    accessor: &Accessor<HookCtx>,
    instance: Instance,
    interface: &str,
    call: ToolCall,
    serving: Serving,
) -> wasmtime::Result<ToolOutcome> {
    type Call = TypedFunc<(ToolCall,), (ToolOutcome,)>;
    let Serving {
        canceller,
        mut cancelled,
        sender,
        stop,
        ..
    } = serving;
    // No progress: the stream ends at once.
    drop(sender);
    let func: Call = export(accessor, instance, interface, "call")?;
    let forwarded = call.clone();
    let staged = accessor.with(|mut store| func.start_call_concurrent(&mut store, (call,)))?;
    let _in_flight = track(accessor, staged.group(), forwarded, stop, &canceller, Duration::ZERO)?;
    tokio::select! {
        biased;
        returned = func.finish_call_concurrent(accessor, staged) => Ok(returned?.0),
        () = cancelled.fired() => {
            Ok(Err(self::cancelled()))
        }
    }
}

/// Register the call before the guest starts. Cancellation revokes
/// pass-through immediately, independently of the target store's event loop.
fn track(
    accessor: &Accessor<HookCtx>,
    id: wasmtime::component::TaskGroupId,
    call: ToolCall,
    stop: Stop,
    canceller: &Canceller,
    grace: Duration,
) -> wasmtime::Result<Forwarded> {
    let (group, hook, services) = accessor.with(|mut store| {
        let ctx = store.data_mut();
        (
            ctx.calls.group(id),
            ctx.hook.name.clone(),
            Arc::downgrade(&ctx.services),
        )
    });
    let group = group.ok_or_else(|| wasmtime::format_err!("missing task group for tool call"))?;
    let forwarded = group.enter(call, stop);
    // A host-side RunningTool may be dropped outside the runtime.
    let runtime = tokio::runtime::Handle::current();
    canceller.on_cancel(Box::new(move || {
        let Some(children) = group.cancel() else { return };
        if children.is_empty() {
            return;
        }
        // Keep only weak kill handles. No process or session is kept alive.
        runtime.spawn(async move {
            if !grace.is_zero() {
                tokio::time::sleep(grace).await;
            }
            let killed = children.iter().filter(|child| child.kill()).count();
            if killed > 0
                && let Some(services) = services.upgrade()
            {
                let mut record = LogRecord::new(
                    LogLevel::Info,
                    HOST,
                    format!("killed {killed} child process(es) of a cancelled tool call in hook `{hook}`"),
                );
                record.fields.insert("hook".to_string(), hook.into());
                record.fields.insert("killed".to_string(), killed.into());
                services.log.write(record);
            }
        });
    }));
    Ok(forwarded)
}

/// The tools `target` lists.
pub(super) async fn list(target: Target) -> Result<Vec<ToolSpec>, HookError> {
    match target {
        Target::End(ends) => ends.list().await,
        Target::Hook(hook) => hook
            .call::<(), (Result<Vec<ToolSpec>, HookError>,)>(&wit::interface(HookKind::Tools), "list", ())
            .await
            .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
    }
}

/// `gate`'s decision on `request`, or the end of the gate stack's.
async fn check(
    gate: Option<HookHandle>,
    ends: &Arc<dyn StackEnds>,
    request: CheckRequest,
) -> Result<Decision, HookError> {
    match gate {
        None => Arc::clone(ends).check(request).await,
        Some(gate) => gate
            .call::<(CheckRequest,), (Result<Decision, HookError>,)>(
                &wit::interface(HookKind::Gate),
                "check",
                (request,),
            )
            .await
            .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use futures::future::BoxFuture;

    use super::super::Routes;
    use super::*;
    use crate::bindings::types::ResultPart;

    /// The ends of every stack, scripted: one tool, `lookup`, and a gate
    /// that does as told. Records what reached them, in order.
    struct Ends {
        decide: fn(ToolCall) -> Decision,
        seen: Mutex<Vec<String>>,
    }

    impl Ends {
        fn deciding(decide: fn(ToolCall) -> Decision) -> Arc<Self> {
            Arc::new(Self {
                decide,
                seen: Mutex::new(Vec::new()),
            })
        }

        fn saw(&self, what: String) {
            self.seen.lock().unwrap().push(what);
        }

        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl StackEnds for Ends {
        fn list(self: Arc<Self>) -> BoxFuture<'static, Result<Vec<ToolSpec>, HookError>> {
            Box::pin(async {
                Ok(vec![ToolSpec {
                    name: "lookup".to_string(),
                    description: String::new(),
                    input_schema: "{}".to_string(),
                    ext: Vec::new(),
                }])
            })
        }

        fn check(self: Arc<Self>, request: CheckRequest) -> BoxFuture<'static, Result<Decision, HookError>> {
            Box::pin(async move {
                self.saw(format!("check {} from {:?}", request.call.arguments, request.origin));
                Ok((self.decide)(request.call))
            })
        }

        fn call(self: Arc<Self>, call: ToolCall) -> BoxFuture<'static, ToolOutcome> {
            Box::pin(async move {
                self.saw(format!("call {}", call.arguments));
                Ok(ToolResult {
                    call_id: call.id,
                    content: vec![ResultPart::Text("found".to_string())],
                    is_error: false,
                    status: None,
                    ext: Vec::new(),
                })
            })
        }

        fn notify(self: Arc<Self>, event: Event) -> BoxFuture<'static, Result<(), HookError>> {
            Box::pin(async move {
                if let Event::Tool(ToolActivity::Refused(refusal)) = event {
                    self.saw(format!("refused {}", refusal.reason));
                }
                Ok(())
            })
        }
    }

    /// The `tools` route of a hook named `caller`, with no other hook in
    /// the graph: every call ends at `ends`.
    fn route(ends: &Arc<Ends>, caller: Caller) -> Route {
        Route {
            calls: Arc::default(),
            interface: wit::interface(HookKind::Tools),
            contract: Contract::Current,
            hook: caller.name.clone(),
            kind: HookKind::Tools,
            outsider: false,
            routes: Arc::new(Routes::default()),
            ends: Arc::clone(ends) as Arc<dyn StackEnds>,
            turn: None,
            activity: None,
            lifecycle: None,
            caller: Some(Arc::new(caller)),
            asker: None,
            asks: crate::session::AskReason::Question,
        }
    }

    fn caller(name: &str) -> Caller {
        Caller {
            name: name.to_string(),
            driver: false,
            joins_tools: false,
            barred: false,
            log: Arc::new(|_| {}),
            lifecycle: None,
        }
    }

    fn driver() -> Caller {
        Caller {
            driver: true,
            ..caller("driver")
        }
    }

    fn lookup(arguments: &str) -> ToolCall {
        ToolCall {
            id: "1".to_string(),
            name: "lookup".to_string(),
            arguments: arguments.to_string(),
        }
    }

    fn outside() -> Within {
        Within { group: None }
    }

    /// The outcome of a call that is settled already, and its progress.
    async fn settled(running: Running) -> (Vec<ToolProgress>, ToolOutcome) {
        let Running { progress, outcome, .. } = running;
        let outcome = outcome
            .now_or_never()
            .expect("the call was settled when it was handed out")
            .expect("no hook failed");
        (progress.collect().await, outcome)
    }

    fn denied(outcome: ToolOutcome) -> String {
        match outcome {
            Err(HookError::Denied(reason)) => reason,
            other => panic!("not denied: {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_allowed_call_is_gated_first_and_ends_with_no_progress_and_its_result() {
        let ends = Ends::deciding(Decision::Allow);
        let running = route(&ends, driver()).run_tool(lookup("{}"), &outside()).await;
        let (progress, outcome) = settled(running).await;
        assert_eq!(progress, [], "the end of the stack reports no progress");
        assert_eq!(outcome.unwrap().content, [ResultPart::Text("found".to_string())]);
        assert_eq!(ends.seen(), ["check {} from None", "call {}"]);
    }

    #[tokio::test]
    async fn a_refused_call_has_an_empty_stream_and_a_future_settled_with_denied() {
        let ends = Ends::deciding(|_| Decision::Deny("not today".to_string()));
        let running = route(&ends, driver()).run_tool(lookup("{}"), &outside()).await;
        assert!(running.canceller.is_none(), "nothing runs that could be cancelled");
        let (progress, outcome) = settled(running).await;
        assert_eq!(progress, []);
        assert_eq!(denied(outcome), "not today");
        assert_eq!(ends.seen(), ["check {} from None"], "the tool never ran");
    }

    #[tokio::test]
    async fn an_unlisted_tool_and_a_retargeted_call_are_refused_before_anything_runs() {
        let ends = Ends::deciding(Decision::Allow);
        let mut unlisted = lookup("{}");
        unlisted.name = "other".to_string();
        let running = route(&ends, driver()).run_tool(unlisted, &outside()).await;
        let (progress, outcome) = settled(running).await;
        assert_eq!(progress, []);
        assert_eq!(denied(outcome), "there is no tool named `other`");
        assert_eq!(ends.seen(), [] as [&str; 0], "not even the gate is asked");

        let ends = Ends::deciding(|mut call| {
            call.name = "other".to_string();
            Decision::Allow(call)
        });
        let running = route(&ends, driver()).run_tool(lookup("{}"), &outside()).await;
        let (progress, outcome) = settled(running).await;
        assert_eq!(progress, []);
        assert_eq!(denied(outcome), RETARGETED);
        assert_eq!(ends.seen(), ["check {} from None"]);
    }

    #[tokio::test]
    async fn a_hook_that_may_not_call_tools_is_refused_and_the_user_is_told() {
        let ends = Ends::deciding(Decision::Allow);
        let barred = Caller {
            barred: true,
            ..caller("gate")
        };
        let running = route(&ends, barred).run_tool(lookup("{}"), &outside()).await;
        let (progress, outcome) = settled(running).await;
        assert_eq!(progress, []);
        assert_eq!(denied(outcome), "hook `gate` may not call tools");
        assert_eq!(ends.seen(), ["refused hook `gate` may not call tools"]);
    }

    #[tokio::test]
    async fn a_gates_rewrite_of_the_arguments_is_what_runs() {
        let ends = Ends::deciding(|mut call| {
            call.arguments = r#"{"safe":true}"#.to_string();
            call.id = "forged".to_string();
            Decision::Allow(call)
        });
        let running = route(&ends, caller("script")).run_tool(lookup("{}"), &outside()).await;
        let (_, outcome) = settled(running).await;
        assert_eq!(outcome.unwrap().call_id, "1", "the call keeps its caller's id");
        assert_eq!(
            ends.seen(),
            [r#"check {} from Some("script")"#, r#"call {"safe":true}"#]
        );
    }

    #[tokio::test]
    async fn only_the_unchanged_call_still_in_flight_passes_ungated() {
        let ends = Ends::deciding(Decision::Allow);
        let middleware = Caller {
            joins_tools: true,
            ..caller("middleware")
        };
        let in_flight = CallGroup::default();
        let within = Within {
            group: Some(in_flight.clone()),
        };
        let route = route(&ends, middleware);
        // The host forwarded this call into the middleware; its result
        // future has not settled.
        let forwarded = in_flight.enter(lookup("{}"), stop().0);
        let _ = settled(route.run_tool(lookup("{}"), &within).await).await;
        assert_eq!(ends.seen(), ["call {}"], "passed down without asking the gate again");
        // An altered call is a new call, gated with the middleware as origin.
        let _ = settled(route.run_tool(lookup(r#"{"more":1}"#), &within).await).await;
        assert_eq!(
            ends.seen()[1..],
            [r#"check {"more":1} from Some("middleware")"#, r#"call {"more":1}"#]
        );
        // Once the call's future settled, or the call was cancelled, the
        // same call is gated again: a finished call cannot be replayed.
        drop(forwarded);
        let _ = settled(route.run_tool(lookup("{}"), &within).await).await;
        assert_eq!(ends.seen()[3..], [r#"check {} from Some("middleware")"#, "call {}"]);
    }

    #[tokio::test]
    async fn a_different_task_cannot_borrow_another_calls_approval() {
        let ends = Ends::deciding(|_| Decision::Deny("denied".into()));
        let route = route(
            &ends,
            Caller {
                joins_tools: true,
                ..caller("middleware")
            },
        );
        let owner = CallGroup::default();
        let _forwarded = owner.enter(lookup("{}"), stop().0);
        let other = Within {
            group: Some(CallGroup::default()),
        };
        let (progress, result) = settled(route.run_tool(lookup("{}"), &other).await).await;
        assert!(progress.is_empty());
        assert_eq!(denied(result), "denied");
    }

    #[tokio::test]
    async fn a_route_without_a_caller_refuses_rather_than_run_ungated() {
        let ends = Ends::deciding(Decision::Allow);
        let mut route = route(&ends, driver());
        route.caller = None;
        let (progress, outcome) = settled(route.run_tool(lookup("{}"), &outside()).await).await;
        assert_eq!(progress, []);
        assert_eq!(denied(outcome), "hook `driver` may not call tools");
        assert_eq!(ends.seen(), [] as [&str; 0]);
    }
}
