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
//! The host also tells the output stack when the driver's calls run
//! (`wit.md` rule 12): `started` once the gates allowed a call, just before
//! it is forwarded, and `finished` with the time the host measured when it
//! returns, or `finished` as interrupted when the driver stops waiting for
//! it. Only the host knows when the gates answered, so only it can report
//! the start of a run and time it. See [`Lifecycle`].

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use aw_data::{HookKind, LogLevel, ResolvedHook};
use tokio::task::JoinHandle;
use wasmtime::component::LinkerInstance;

use super::actor::InFlight;
use super::{HookHandle, Route, Routes, Target, failed};
use crate::bindings::types::{
    CheckRequest, Decision, Event, HookError, ResultPart, ToolActivity, ToolCall, ToolRefusal, ToolResult, ToolRun,
    ToolSpec,
};
use crate::ends::StackEnds;
use crate::host::LogRecord;
use crate::host::log::HOST;
use crate::sandbox::{HookCtx, Services};
use crate::session::describe;
use crate::wit;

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
    /// The calls the host forwarded into this hook and still has in flight.
    in_flight: Arc<InFlight>,
    services: Arc<Services>,
    /// Set for the driver: the host reports its calls' runs.
    lifecycle: Option<Arc<Lifecycle>>,
}

impl Caller {
    /// `lifecycle` is the driver's, shared with its `output` route; `None`
    /// for every other hook.
    pub(super) fn of(
        hook: &ResolvedHook,
        in_flight: Arc<InFlight>,
        services: Arc<Services>,
        lifecycle: Option<Arc<Lifecycle>>,
    ) -> Self {
        Self {
            name: hook.name.clone(),
            driver: hook.joins(HookKind::Driver),
            joins_tools: hook.joins(HookKind::Tools),
            barred: barred(hook),
            in_flight,
            services,
            lifecycle,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Where the host reports tool activity: the hook the driver's `output`
/// import goes to, so the reports reach the hook that would have seen the
/// driver's own. Only other hooks' refusals go to the main output stack.
#[derive(Clone)]
pub(super) struct Reporter {
    routes: Arc<Routes>,
    ends: Arc<dyn StackEnds>,
    /// The hook whose `output` route to use, if any.
    hook: Option<String>,
}

impl Reporter {
    pub(super) fn new(routes: Arc<Routes>, ends: Arc<dyn StackEnds>, hook: Option<String>) -> Self {
        Self { routes, ends, hook }
    }

    /// Tells the output stack about `event`. What it answers changes
    /// nothing: the call goes on whether it was shown or not.
    pub(super) async fn notify(&self, event: Event) {
        let output = match &self.hook {
            Some(hook) => self.routes.get(hook, HookKind::Output),
            None => self.routes.output(),
        };
        match output {
            Some(output) => {
                let _ = output
                    .call::<(Event,), (Result<(), HookError>,)>(&wit::interface(HookKind::Output), "notify", (event,))
                    .await;
            }
            None => {
                let _ = Arc::clone(&self.ends).notify(event).await;
            }
        }
    }
}

/// The driver's tool calls as the host reports them to the output stack.
///
/// - Every call the gates allow is reported `started` right before it is
///   forwarded, and `finished` exactly once after it: with its result and the
///   time from forwarding to returning, or as interrupted when the driver
///   stops waiting for it (its `tools.call` is dropped) or ends the turn with
///   it still running. A refused call is never `started`.
/// - A driver built before the host reported runs sends `started` itself
///   before it calls. Such a call is not reported by the host, so its own
///   `started` and `finished` stand and nothing is shown twice: the adapter
///   that keeps older drivers' output unchanged (`wit.md` rule 2).
/// - Before the driver's next event reaches the output stack, every report
///   of an abandoned call has been delivered, so an interrupted call's line
///   ends before the turn does.
#[derive(Default)]
pub(super) struct Lifecycle {
    state: Mutex<LifecycleState>,
}

#[derive(Default)]
struct LifecycleState {
    /// An approval still pending when a turn ends must never start a call
    /// in a later turn.
    turn: u64,
    /// The ids of calls the driver reported `started` itself and has not
    /// ended.
    self_reported: HashSet<String>,
    /// The calls reported `started` and not yet `finished`, each with its
    /// token and when it was forwarded.
    running: Vec<(u64, ToolCall, Instant)>,
    next: u64,
    /// The reports of abandoned calls, still being delivered.
    sending: Vec<JoinHandle<()>>,
}

impl Lifecycle {
    /// Notes what the driver tells the output stack, before it is
    /// forwarded: the `started` it reports itself marks a call the host
    /// must not report; its `finished` or `refused` ends that, and so does
    /// the end of the turn.
    pub(super) fn observe(&self, event: &Event) {
        let mut state = lock(&self.state);
        match event {
            Event::Tool(ToolActivity::Started(call)) => {
                state.self_reported.insert(call.id.clone());
            }
            Event::Tool(ToolActivity::Finished(run)) => {
                state.self_reported.remove(&run.call.id);
            }
            Event::Tool(ToolActivity::Refused(refusal)) => {
                state.self_reported.remove(&refusal.call.id);
            }
            Event::TurnEnd | Event::Error(_) | Event::SessionEnd => {
                state.turn = state.turn.wrapping_add(1);
                state.self_reported.clear();
            }
            _ => {}
        }
    }

    /// Discard a decision if the driver stopped waiting during the check.
    async fn in_turn<T>(driver: Option<&Self>, check: impl Future<Output = T>) -> Option<T> {
        let turn = || driver.map(|lifecycle| lock(&lifecycle.state).turn);
        let requested = turn();
        let decision = check.await;
        (turn() == requested).then_some(decision)
    }

    /// Whether the driver reported `started` for call `id` itself.
    fn reported_by_driver(&self, id: &str) -> bool {
        lock(&self.state).self_reported.contains(id)
    }

    /// Records `call` as running from now until the returned guard ends it.
    fn start(self: &Arc<Self>, call: ToolCall, reporter: Reporter) -> Running {
        let mut state = lock(&self.state);
        let token = state.next;
        state.next += 1;
        state.running.push((token, call, Instant::now()));
        Running {
            lifecycle: Arc::clone(self),
            token,
            reporter,
        }
    }

    /// Restarts the clock unless the turn ended during the start report.
    fn restart(&self, token: u64) -> bool {
        if let Some(entry) = lock(&self.state)
            .running
            .iter_mut()
            .find(|(running, _, _)| *running == token)
        {
            entry.2 = Instant::now();
            true
        } else {
            false
        }
    }

    /// Ends the run `token`, if it has not ended: the call and when it
    /// started. A run ends once, so it is reported `finished` once.
    fn end(&self, token: u64) -> Option<(ToolCall, Instant)> {
        let mut state = lock(&self.state);
        let at = state.running.iter().position(|(running, _, _)| *running == token)?;
        let (_, call, started) = state.running.remove(at);
        Some((call, started))
    }

    /// Delivers what must reach the output stack before the driver's
    /// `event`: the reports of calls it abandoned, and, when `event` ends
    /// the turn or the session, `finished` as interrupted for every call
    /// still running, which the driver no longer waits for.
    pub(super) async fn settle(&self, event: &Event, reporter: &Reporter) {
        let sending = std::mem::take(&mut lock(&self.state).sending);
        for report in sending {
            let _ = report.await;
        }
        if !matches!(event, Event::TurnEnd | Event::Error(_) | Event::SessionEnd) {
            return;
        }
        let left = std::mem::take(&mut lock(&self.state).running);
        for (_, call, started) in left {
            let result = interrupted(&call.id);
            reporter.notify(finished(call, result, started)).await;
        }
    }
}

/// One running call of the driver's, from `started` until its `finished`.
/// Dropped before it is finished, when the driver stops waiting for the
/// call, it reports the call as interrupted.
struct Running {
    lifecycle: Arc<Lifecycle>,
    token: u64,
    reporter: Reporter,
}

impl Running {
    /// Reports the call `finished` with `result`, unless it already ended.
    async fn finish(self, result: ToolResult) {
        if let Some((call, started)) = self.lifecycle.end(self.token) {
            self.reporter.notify(finished(call, result, started)).await;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Dropping cannot wait, so a task delivers the report; the driver's
        // next event waits for it (`Lifecycle::settle`). Without a runtime
        // the call stays running, and the end of the turn reports it.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some((call, started)) = self.lifecycle.end(self.token) else {
            return;
        };
        let event = finished(call.clone(), interrupted(&call.id), started);
        let reporter = self.reporter.clone();
        let report = runtime.spawn(async move { reporter.notify(event).await });
        lock(&self.lifecycle.state).sending.push(report);
    }
}

/// `finished` for `call`, which ran from `started` until now.
fn finished(call: ToolCall, result: ToolResult, started: Instant) -> Event {
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Event::Tool(ToolActivity::Finished(ToolRun {
        call,
        result,
        duration_ms,
    }))
}

/// The extension marking an interrupted call's result (`aw.interrupted`).
pub(crate) const INTERRUPTED_EXT: &str = "aw.interrupted";

/// The result of a call the user interrupted before it returned: failed,
/// with the status `interrupted` and `aw.interrupted`, as
/// `aw::ToolResult::interrupted` makes it for a driver.
pub(crate) fn interrupted(call_id: &str) -> ToolResult {
    ToolResult {
        call_id: call_id.to_string(),
        content: vec![ResultPart::Text("the call was interrupted by the user".to_string())],
        is_error: true,
        status: Some("interrupted".to_string()),
        ext: vec![(INTERRUPTED_EXT.to_string(), "true".to_string())],
    }
}

/// The result shown for a call whose tools hook failed with `error` rather
/// than returning a result: failed, saying why.
fn failed_result(call_id: &str, error: &HookError) -> ToolResult {
    ToolResult {
        call_id: call_id.to_string(),
        content: vec![ResultPart::Text(describe(error))],
        is_error: true,
        status: None,
        ext: Vec::new(),
    }
}

/// Runs `call` through `forward`, reporting it to `reporter` as it runs:
/// `started` first, then `finished` with its result and the time the host
/// measured, or as interrupted when the returned future is dropped first.
/// What `forward` returns is returned unchanged; a hook error is shown as
/// a failed result.
async fn run_reported(
    lifecycle: &Arc<Lifecycle>,
    reporter: Reporter,
    call: ToolCall,
    forward: impl Future<Output = Result<ToolResult, HookError>>,
) -> Result<ToolResult, HookError> {
    let call_id = call.id.clone();
    // Running before `started` is sent, so a drop while it is sent still
    // ends the call.
    let running = lifecycle.start(call.clone(), reporter.clone());
    reporter.notify(Event::Tool(ToolActivity::Started(call))).await;
    // The clock runs from here: the call is forwarded now.
    if !lifecycle.restart(running.token) {
        return Ok(interrupted(&call_id));
    }
    let outcome = forward.await;
    let result = match &outcome {
        Ok(result) => result.clone(),
        Err(error) => failed_result(&call_id, error),
    };
    running.finish(result).await;
    outcome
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

/// The reason a call to a tool the stack does not list is refused with.
pub(crate) fn unlisted(call: &ToolCall) -> String {
    format!("there is no tool named `{}`", call.name)
}

/// The reason a gate's `allow` that names another tool is refused with.
pub(crate) const RETARGETED: &str = "the gate rewrote the call to another tool";

impl Route {
    /// Defines `tools.call` through the host's gating.
    pub(super) fn tool_call(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        let route = self.clone();
        instance.func_wrap_concurrent("call", move |_, (call,): (ToolCall,)| {
            let route = route.clone();
            Box::pin(async move { Ok((route.call_tool(call).await,)) })
        })
    }

    /// Runs `call` if the gates allow it, else refuses it.
    async fn call_tool(&self, call: ToolCall) -> Result<ToolResult, HookError> {
        let Some(caller) = self.caller.clone() else {
            // Only `tools` routes are linked through here, and each has
            // its caller; refuse rather than run a call ungated.
            return Err(HookError::Denied(Refused::barred(&self.hook).shown));
        };
        if caller.joins_tools && caller.in_flight.contains(&call) {
            return forward(self.target(), call).await;
        }
        let check = self.gate(&caller, &call);
        let Some(decision) = Lifecycle::in_turn(caller.lifecycle.as_deref(), check).await else {
            return Ok(interrupted(&call.id));
        };
        match decision {
            Ok(allowed) => match caller
                .lifecycle
                .as_ref()
                .filter(|lifecycle| !lifecycle.reported_by_driver(&allowed.id))
            {
                Some(lifecycle) => {
                    let forwarded = forward(self.target(), allowed.clone());
                    run_reported(lifecycle, self.reporter(&caller), allowed, forwarded).await
                }
                None => forward(self.target(), allowed).await,
            },
            Err(refused) => {
                if !caller.driver {
                    self.report(&caller, &call, refused.shown).await;
                }
                Err(refused.error)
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
        let Some(spec) = listed.into_iter().find(|spec| spec.name == call.name) else {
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

    /// Logs a refusal of a hook's call and shows it to the user through the
    /// head of the main output stack, as refused tool activity.
    async fn report(&self, caller: &Caller, call: &ToolCall, reason: String) {
        let mut record = LogRecord::new(LogLevel::Warn, HOST, format!("refused a tool call: {reason}"));
        record.fields.insert("hook".to_string(), caller.name.clone().into());
        record.fields.insert("tool".to_string(), call.name.clone().into());
        record.fields.insert("reason".to_string(), reason.clone().into());
        caller.services.log.write(record);
        let event = Event::Tool(ToolActivity::Refused(ToolRefusal {
            call: call.clone(),
            reason,
        }));
        // Another hook's calls go to the head of the main output stack.
        Reporter::new(Arc::clone(&self.routes), Arc::clone(&self.ends), None)
            .notify(event)
            .await;
    }

    /// Where the host reports `caller`'s tool activity.
    fn reporter(&self, caller: &Caller) -> Reporter {
        Reporter::new(
            Arc::clone(&self.routes),
            Arc::clone(&self.ends),
            Some(caller.name.clone()),
        )
    }
}

/// Forwards `call` to `target`, the next hook of the tools stack or its end.
async fn forward(target: Target, call: ToolCall) -> Result<ToolResult, HookError> {
    match target {
        Target::End(ends) => ends.call(call).await,
        Target::Hook(hook) => call_tool(&hook, call)
            .await
            .unwrap_or_else(|failure| Err(failed(&failure))),
    }
}

/// Calls `tools.call` on `target`, holding the call in flight there while
/// it runs, so the hook may pass it down ungated. When the caller stops
/// waiting (the user interrupted the turn), the hook stops serving the
/// call, so it no longer counts as in flight. Wasmtime does not cancel the
/// hook's task: a program it started runs until it exits or the hook's
/// `call_timeout_ms` ends it.
pub(crate) async fn call_tool(
    target: &HookHandle,
    call: ToolCall,
) -> Result<Result<ToolResult, HookError>, crate::error::HookFailure> {
    let _in_flight = target.in_flight().enter(call.clone());
    target
        .call_cancellable::<(ToolCall,), (Result<ToolResult, HookError>,)>(
            &wit::interface(HookKind::Tools),
            "call",
            (call,),
        )
        .await
        .map(|(result,)| result)
}

/// The tools `target` lists.
async fn list(target: Target) -> Result<Vec<ToolSpec>, HookError> {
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
    use std::time::Duration;

    use futures::future::BoxFuture;

    use super::*;

    /// The end of the output stack, recording each event in order.
    #[derive(Default)]
    struct Shown {
        events: Mutex<Vec<Event>>,
    }

    impl StackEnds for Shown {
        fn notify(self: Arc<Self>, event: Event) -> BoxFuture<'static, Result<(), HookError>> {
            lock(&self.events).push(event);
            Box::pin(async { Ok(()) })
        }
    }

    /// What `shown` saw, one line per event: `started <id>`, `finished
    /// <id> ok|failed|interrupted`, or the event's kind.
    fn lines(shown: &Shown) -> Vec<String> {
        lock(&shown.events)
            .iter()
            .map(|event| match event {
                Event::Tool(ToolActivity::Started(call)) => format!("started {}", call.id),
                Event::Tool(ToolActivity::Finished(run)) => {
                    let interrupted = run
                        .result
                        .ext
                        .iter()
                        .any(|(key, value)| key == INTERRUPTED_EXT && value == "true");
                    let state = match (interrupted, run.result.is_error) {
                        (true, _) => "interrupted",
                        (false, true) => "failed",
                        (false, false) => "ok",
                    };
                    format!("finished {} {state}", run.call.id)
                }
                Event::Tool(ToolActivity::Refused(refusal)) => format!("refused {}", refusal.call.id),
                Event::TurnEnd => "turn-end".to_string(),
                _ => "other".to_string(),
            })
            .collect()
    }

    fn durations(shown: &Shown) -> Vec<(String, u64)> {
        lock(&shown.events)
            .iter()
            .filter_map(|event| match event {
                Event::Tool(ToolActivity::Finished(run)) => Some((run.call.id.clone(), run.duration_ms)),
                _ => None,
            })
            .collect()
    }

    fn setup() -> (Arc<Lifecycle>, Reporter, Arc<Shown>) {
        let shown = Arc::new(Shown::default());
        let reporter = Reporter::new(
            Arc::new(Routes::default()),
            Arc::clone(&shown) as Arc<dyn StackEnds>,
            Some("driver".to_string()),
        );
        (Arc::new(Lifecycle::default()), reporter, shown)
    }

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "shell".to_string(),
            arguments: r#"{"command":"sleep 1"}"#.to_string(),
        }
    }

    fn ok(id: &str) -> ToolResult {
        ToolResult {
            call_id: id.to_string(),
            content: vec![ResultPart::Text("done".to_string())],
            is_error: false,
            status: None,
            ext: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_driver_at_the_end_of_its_output_stack_does_not_report_to_another_stack() {
        let (_, reporter, shown) = setup();
        let hook = crate::error::HookRef {
            name: "main".into(),
            location: None,
        };
        let (main, inbox) = HookHandle::new(hook, Arc::new(InFlight::default()));
        drop(inbox);
        reporter.routes.replace(super::super::Table {
            output: Some(main),
            ..Default::default()
        });
        reporter.notify(Event::TurnEnd).await;
        assert_eq!(lines(&shown), ["turn-end"]);
    }

    #[tokio::test]
    async fn an_approval_cannot_outlive_the_turn_that_requested_it() {
        let lifecycle = Lifecycle::default();
        let late = Lifecycle::in_turn(Some(&lifecycle), async {
            lifecycle.observe(&Event::TurnEnd);
            lifecycle.observe(&Event::TurnStart);
            Decision::Allow(call("1"))
        })
        .await;
        assert!(late.is_none());
        let next = Lifecycle::in_turn(Some(&lifecycle), async { Decision::Allow(call("2")) }).await;
        assert!(matches!(next, Some(Decision::Allow(approved)) if approved.id == "2"));
    }

    #[tokio::test]
    async fn a_turn_ending_during_the_start_report_does_not_launch_the_tool() {
        let (lifecycle, reporter, _) = setup();
        struct SlowOutput;
        impl StackEnds for SlowOutput {
            fn notify(self: Arc<Self>, event: Event) -> BoxFuture<'static, Result<(), HookError>> {
                Box::pin(async move {
                    if matches!(event, Event::Tool(ToolActivity::Started(_))) {
                        tokio::task::yield_now().await;
                    }
                    Ok(())
                })
            }
        }
        let reporter = Reporter {
            ends: Arc::new(SlowOutput),
            ..reporter
        };
        let run = run_reported(&lifecycle, reporter.clone(), call("1"), async {
            panic!("a run already reported as interrupted must not start")
        });
        let (outcome, ()) = tokio::join!(biased; run, lifecycle.settle(&Event::TurnEnd, &reporter));
        assert!(matches!(outcome, Ok(result) if result.status.as_deref() == Some("interrupted")));
    }

    #[tokio::test]
    async fn a_run_is_started_before_it_is_forwarded_and_finished_after_it_returns() {
        let (lifecycle, reporter, shown) = setup();
        let seen = Arc::clone(&shown);
        let forward = async move {
            // The output stack was told before the tool runs.
            assert_eq!(lines(&seen), ["started 1"]);
            Ok(ok("1"))
        };
        let result = run_reported(&lifecycle, reporter, call("1"), forward).await;
        assert!(matches!(result, Ok(ref result) if !result.is_error));
        assert_eq!(lines(&shown), ["started 1", "finished 1 ok"]);
        assert!(lock(&lifecycle.state).running.is_empty());
    }

    #[tokio::test]
    async fn the_host_times_a_run_from_forwarding_to_returning() {
        let (lifecycle, reporter, shown) = setup();
        let forward = async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            Ok(ok("1"))
        };
        assert!(run_reported(&lifecycle, reporter, call("1"), forward).await.is_ok());
        let durations = durations(&shown);
        assert_eq!(durations.len(), 1);
        let (id, duration_ms) = &durations[0];
        assert_eq!(id, "1");
        assert!((60..5_000).contains(duration_ms), "{duration_ms}");
    }

    #[tokio::test]
    async fn a_hook_error_is_shown_as_a_failed_run_and_returned_unchanged() {
        let (lifecycle, reporter, shown) = setup();
        let forward = async { Err(HookError::Failed("the tools hook trapped".to_string())) };
        let result = run_reported(&lifecycle, reporter, call("1"), forward).await;
        assert!(matches!(result, Err(HookError::Failed(ref message)) if message == "the tools hook trapped"));
        assert_eq!(lines(&shown), ["started 1", "finished 1 failed"]);
        let events = lock(&shown.events);
        let Event::Tool(ToolActivity::Finished(run)) = &events[1] else {
            panic!("the second event is not `finished`");
        };
        assert_eq!(run.result.call_id, "1");
        assert!(matches!(
            &run.result.content[..],
            [ResultPart::Text(text)] if text.contains("the tools hook trapped")
        ));
    }

    #[tokio::test]
    async fn concurrent_runs_are_each_started_and_finished_with_their_own_id() {
        let (lifecycle, reporter, shown) = setup();
        let (release_a, wait_a) = tokio::sync::oneshot::channel::<()>();
        let a = run_reported(&lifecycle, reporter.clone(), call("a"), async move {
            let _ = wait_a.await;
            Ok(ok("a"))
        });
        let b = run_reported(&lifecycle, reporter, call("b"), async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = release_a.send(());
            Ok(ok("b"))
        });
        let (a, b) = tokio::join!(a, b);
        assert_eq!(a.map(|result| result.call_id).ok().as_deref(), Some("a"));
        assert_eq!(b.map(|result| result.call_id).ok().as_deref(), Some("b"));
        // Both start before either ends; `b` ends first, then `a`.
        assert_eq!(
            lines(&shown),
            ["started a", "started b", "finished b ok", "finished a ok"]
        );
    }

    #[tokio::test]
    async fn a_dropped_run_is_finished_as_interrupted_before_the_drivers_next_event() {
        let (lifecycle, reporter, shown) = setup();
        let run = run_reported(&lifecycle, reporter.clone(), call("1"), std::future::pending());
        // The driver stops waiting once the call has started.
        let stopped = tokio::time::timeout(Duration::from_millis(30), run).await;
        assert!(stopped.is_err(), "a pending call does not return");
        lifecycle.settle(&Event::TurnEnd, &reporter).await;
        assert_eq!(lines(&shown), ["started 1", "finished 1 interrupted"]);
        let durations = durations(&shown);
        // The clock starts once `started` is sent, a little after the wait began.
        assert!(durations[0].1 >= 20, "{durations:?}");
        // Nothing is left running, and nothing is reported twice.
        lifecycle.settle(&Event::TurnEnd, &reporter).await;
        assert_eq!(lines(&shown).len(), 2);
    }

    #[tokio::test]
    async fn a_run_still_going_when_the_turn_ends_is_finished_as_interrupted_once() {
        let (lifecycle, reporter, shown) = setup();
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let task = {
            let lifecycle = Arc::clone(&lifecycle);
            let reporter = reporter.clone();
            tokio::spawn(async move {
                run_reported(&lifecycle, reporter, call("1"), async move {
                    let _ = wait.await;
                    Ok(ok("1"))
                })
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while lines(&shown).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // An event that does not end the turn leaves the call running.
        lifecycle.settle(&Event::TurnStart, &reporter).await;
        assert_eq!(lines(&shown), ["started 1"]);
        lifecycle.settle(&Event::TurnEnd, &reporter).await;
        assert_eq!(lines(&shown), ["started 1", "finished 1 interrupted"]);
        // When the call returns after all, it is not reported again; the
        // caller still gets its result.
        let _ = release.send(());
        let returned = task.await.ok().and_then(Result::ok).map(|result| result.call_id);
        assert_eq!(returned.as_deref(), Some("1"));
        assert_eq!(lines(&shown), ["started 1", "finished 1 interrupted"]);
    }

    #[test]
    fn a_driver_that_reports_started_itself_is_not_reported_by_the_host() {
        let lifecycle = Lifecycle::default();
        lifecycle.observe(&Event::Tool(ToolActivity::Started(call("1"))));
        assert!(lifecycle.reported_by_driver("1"));
        assert!(!lifecycle.reported_by_driver("2"));
        lifecycle.observe(&Event::Tool(ToolActivity::Finished(ToolRun {
            call: call("1"),
            result: ok("1"),
            duration_ms: 3,
        })));
        assert!(!lifecycle.reported_by_driver("1"), "its own finished ends it");
        lifecycle.observe(&Event::Tool(ToolActivity::Started(call("2"))));
        lifecycle.observe(&Event::Tool(ToolActivity::Refused(ToolRefusal {
            call: call("2"),
            reason: "the user said no".to_string(),
        })));
        assert!(!lifecycle.reported_by_driver("2"), "its own refused ends it");
        lifecycle.observe(&Event::Tool(ToolActivity::Started(call("3"))));
        lifecycle.observe(&Event::TurnEnd);
        assert!(!lifecycle.reported_by_driver("3"), "the turn's end ends it");
    }

    #[test]
    fn an_interrupted_result_is_marked_as_the_sdk_marks_it() {
        let result = interrupted("7");
        assert_eq!(result.call_id, "7");
        assert!(result.is_error);
        assert_eq!(result.status.as_deref(), Some("interrupted"));
        assert_eq!(result.ext, [("aw.interrupted".to_string(), "true".to_string())]);
    }
}
