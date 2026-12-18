//! The host's reports of the driver's tool calls (`wit.md` rule 12).
//!
//! The host tells the output stack when the driver's calls run: `started`
//! once the gates allowed a call, just before it is forwarded, and
//! `finished` with the time the host measured when it returns, or
//! `finished` as interrupted when the driver stops waiting for it. Only the
//! host knows when the gates answered, so only it can report the start of a
//! run and time it. The driver reports the call's progress, which it reads
//! from the call's stream, and its refusals.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use aw_data::HookKind;
use futures::FutureExt;
use tokio::task::JoinHandle;

use super::super::{Routes, failed, notify};
use super::Running;
#[cfg(test)]
use super::ToolOutcome;
use crate::bindings::types::{Event, HookError, ResultPart, ToolActivity, ToolCall, ToolResult, ToolRun};
use crate::ends::StackEnds;
use crate::session::describe;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Where the host reports tool activity: the hook the driver's `output`
/// import goes to, so the reports reach the hook that would have seen the
/// driver's own. Only other hooks' refusals go to the main output stack.
#[derive(Clone)]
pub(in crate::graph) struct Reporter {
    routes: Arc<Routes>,
    ends: Arc<dyn StackEnds>,
    /// The hook whose `output` route to use; none for the main stack.
    hook: Option<String>,
}

impl Reporter {
    pub(in crate::graph) fn new(routes: Arc<Routes>, ends: Arc<dyn StackEnds>, hook: Option<String>) -> Self {
        Self { routes, ends, hook }
    }

    /// Tells the output stack about `event`. What it answers changes
    /// nothing: the call goes on whether it was shown or not.
    pub(in crate::graph) async fn notify(&self, event: Event) {
        let output = match &self.hook {
            Some(hook) => self.routes.get(hook, HookKind::Output),
            None => self.routes.output(),
        };
        match output {
            Some(output) => {
                let _ = notify(&output, event).await;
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
///   stops waiting for it (it drops the call's future) or ends the turn with
///   it still running. A refused call is never `started`.
/// - A driver that sends `started` itself before it calls, as drivers built
///   before the host reported runs do, keeps its own reports: the host does
///   not report that call, so nothing is shown twice (`wit.md` rule 2).
/// - Before the driver's next event reaches the output stack, every report
///   of an abandoned call has been delivered, so an interrupted call's line
///   ends before the turn does.
#[derive(Default)]
pub(in crate::graph) struct Lifecycle {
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
    pub(in crate::graph) fn observe(&self, event: &Event) {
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

    /// `check`'s answer, unless the turn that asked ended meanwhile: the
    /// driver stopped waiting during the check.
    pub(super) async fn in_turn<T>(driver: Option<&Self>, check: impl Future<Output = T>) -> Option<T> {
        let turn = || driver.map(|lifecycle| lock(&lifecycle.state).turn);
        let requested = turn();
        let decision = check.await;
        (turn() == requested).then_some(decision)
    }

    /// Whether the driver's progress for call `id` is passed on: the call
    /// is running, as the host or the driver itself reported it. Progress
    /// the driver relays after the host reported the call `finished` would
    /// show a call that is over as running again.
    pub(in crate::graph) fn shows_progress(&self, id: &str) -> bool {
        let state = lock(&self.state);
        state.self_reported.contains(id) || state.running.iter().any(|(_, call, _)| call.id == id)
    }

    /// Whether the driver reported `started` for call `id` itself.
    pub(super) fn reported_by_driver(&self, id: &str) -> bool {
        lock(&self.state).self_reported.contains(id)
    }

    /// Records `call` as running from now until the returned guard ends it.
    fn start(self: &Arc<Self>, call: ToolCall, reporter: Reporter) -> Run {
        let mut state = lock(&self.state);
        let token = state.next;
        state.next += 1;
        state.running.push((token, call, Instant::now()));
        Run {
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
    pub(in crate::graph) async fn settle(&self, event: &Event, reporter: &Reporter) {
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
struct Run {
    lifecycle: Arc<Lifecycle>,
    token: u64,
    reporter: Reporter,
}

impl Run {
    /// Reports the call `finished` with `result`, unless it already ended.
    async fn finish(self, result: ToolResult) {
        if let Some((call, started)) = self.lifecycle.end(self.token) {
            self.reporter.notify(finished(call, result, started)).await;
        }
    }
}

impl Drop for Run {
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
        content: vec![ResultPart::Text("[interrupted by the user]".to_string())],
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

/// Runs `call` with `forward`, reporting it to `reporter` as it runs:
/// `started` first, then `finished` with its result and the time the host
/// measured, or as interrupted when the call's future is dropped first.
/// The call's progress and what it returns are passed on unchanged; a hook
/// that failed is shown as a failed result.
pub(super) async fn run_reported<F>(
    lifecycle: &Arc<Lifecycle>,
    reporter: Reporter,
    call: ToolCall,
    forward: impl FnOnce(ToolCall) -> F,
) -> Running
where
    F: Future<Output = Running>,
{
    let call_id = call.id.clone();
    // Running before `started` is sent, so a drop while it is sent still
    // ends the call.
    let run = lifecycle.start(call.clone(), reporter.clone());
    reporter.notify(Event::Tool(ToolActivity::Started(call.clone()))).await;
    // The clock runs from here: the call is forwarded now.
    if !lifecycle.restart(run.token) {
        return Running::settled(Ok(interrupted(&call_id)));
    }
    let Running {
        progress,
        outcome,
        canceller,
    } = forward(call).await;
    let outcome = async move {
        let outcome = outcome.await;
        let result = match &outcome {
            Ok(Ok(result)) => result.clone(),
            Ok(Err(error)) => failed_result(&call_id, error),
            Err(failure) => failed_result(&call_id, &failed(failure)),
        };
        run.finish(result).await;
        outcome
    };
    Running {
        progress,
        outcome: outcome.boxed(),
        canceller,
    }
}

/// What a call answered, as its caller sees it.
#[cfg(test)]
async fn answer(running: Running) -> ToolOutcome {
    running.result().await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::time::Duration;

    use futures::future::BoxFuture;

    use super::*;
    use crate::bindings::types::ToolRefusal;
    use crate::error::HookRef;
    use crate::graph::HookHandle;
    use crate::wit::Contract;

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

    /// A forward whose call answers what `outcome` resolves to.
    fn answering(
        outcome: impl Future<Output = ToolOutcome> + Send + 'static,
    ) -> impl FnOnce(ToolCall) -> std::future::Ready<Running> {
        move |_| {
            std::future::ready(Running {
                progress: crate::graph::Bridged::from_items(Vec::new()),
                outcome: outcome.map(Ok).boxed(),
                canceller: None,
            })
        }
    }

    #[tokio::test]
    async fn a_driver_at_the_end_of_its_output_stack_does_not_report_to_another_stack() {
        let (_, reporter, shown) = setup();
        let hook = HookRef {
            name: "main".into(),
            location: None,
        };
        let (main, inbox) = HookHandle::new(hook, Contract::Current);
        drop(inbox);
        reporter.routes.replace(super::super::super::Table {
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
            "first"
        })
        .await;
        assert!(late.is_none());
        let next = Lifecycle::in_turn(Some(&lifecycle), async { "second" }).await;
        assert_eq!(next, Some("second"));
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
        let run = run_reported(&lifecycle, reporter.clone(), call("1"), |_| async {
            panic!("a run already reported as interrupted must not start")
        });
        let (running, ()) = tokio::join!(biased; run, lifecycle.settle(&Event::TurnEnd, &reporter));
        let outcome = answer(running).await;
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
        let running = run_reported(&lifecycle, reporter, call("1"), answering(forward)).await;
        let result = answer(running).await;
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
        let running = run_reported(&lifecycle, reporter, call("1"), answering(forward)).await;
        assert!(answer(running).await.is_ok());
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
        let running = run_reported(&lifecycle, reporter, call("1"), answering(forward)).await;
        let result = answer(running).await;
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
        let a = run_reported(
            &lifecycle,
            reporter.clone(),
            call("a"),
            answering(async move {
                let _ = wait_a.await;
                Ok(ok("a"))
            }),
        );
        let b = run_reported(
            &lifecycle,
            reporter,
            call("b"),
            answering(async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let _ = release_a.send(());
                Ok(ok("b"))
            }),
        );
        let (a, b) = tokio::join!(a, b);
        let (a, b) = tokio::join!(answer(a), answer(b));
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
        let running = run_reported(
            &lifecycle,
            reporter.clone(),
            call("1"),
            answering(std::future::pending()),
        )
        .await;
        // The driver stops waiting once the call has started.
        let stopped = tokio::time::timeout(Duration::from_millis(30), answer(running)).await;
        assert!(stopped.is_err(), "a pending call does not return");
        lifecycle.settle(&Event::TurnEnd, &reporter).await;
        assert_eq!(lines(&shown), ["started 1", "finished 1 interrupted"]);
        let durations = durations(&shown);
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
                let forward = answering(async move {
                    let _ = wait.await;
                    Ok(ok("1"))
                });
                answer(run_reported(&lifecycle, reporter, call("1"), forward).await).await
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

    #[tokio::test]
    async fn progress_is_shown_only_while_its_call_runs() {
        let (lifecycle, reporter, _) = setup();
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let running = run_reported(
            &lifecycle,
            reporter,
            call("1"),
            answering(async move {
                let _ = wait.await;
                Ok(ok("1"))
            }),
        )
        .await;
        assert!(lifecycle.shows_progress("1"), "started by the host");
        assert!(!lifecycle.shows_progress("2"), "never started");
        let _ = release.send(());
        assert!(answer(running).await.is_ok());
        assert!(!lifecycle.shows_progress("1"), "late progress after `finished`");
        lifecycle.observe(&Event::Tool(ToolActivity::Started(call("3"))));
        assert!(lifecycle.shows_progress("3"), "started by the driver itself");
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
