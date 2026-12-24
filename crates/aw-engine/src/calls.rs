//! What each call into a hook started, so cancelling the call can end it.
//!
//! Wasmtime cannot cancel a guest task from the host, so a cancelled
//! `tools.call` is ended from outside: the host tells the hook (see
//! [`graph`](crate::graph)), and then ends what the call itself started and
//! left running. To know what that is, every store reports which call into
//! its hook is running at each moment ([`TaskGroupHook`]): the task group of
//! one host-to-guest call, which also covers the work the guest spawned after
//! its export returned. A child process the hook starts, and a `tools.call`
//! it makes, is recorded under the group running then.
//!
//! The record is per store and per group, so ending a call can only reach
//! what that same call of that same hook started: never another hook's
//! processes, and never another call's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll};

use futures::channel::oneshot;
use futures::future::{FutureExt, Shared};
use wasmtime::component::{TaskGroupHook, TaskGroupId};

use crate::bindings::types::ToolCall;
use crate::host::KillHandle;
use crate::session::AskReason;

/// Tells that a call was cancelled, or that it is over. Cheap to clone;
/// every clone is told.
#[derive(Clone)]
pub(crate) struct Cancelled(Option<Shared<oneshot::Receiver<()>>>);

impl Cancelled {
    /// Whether it happened; else `cx` is woken when it does.
    pub(crate) fn poll_fired(&mut self, cx: &mut Context<'_>) -> bool {
        match &mut self.0 {
            None => true,
            Some(signal) => {
                let fired = signal.poll_unpin(cx).is_ready();
                if fired {
                    self.0 = None;
                }
                fired
            }
        }
    }

    /// Waits until it happens.
    pub(crate) async fn fired(&mut self) {
        std::future::poll_fn(|cx| {
            if self.poll_fired(cx) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

/// What fires a [`Cancelled`]: dropping it does.
pub(crate) struct Stop(#[allow(dead_code, reason = "held to be dropped")] oneshot::Sender<()>);

/// A signal that fires when its [`Stop`] is dropped.
pub(crate) fn stop() -> (Stop, Cancelled) {
    let (sender, receiver) = oneshot::channel();
    (Stop(sender), Cancelled(Some(receiver.shared())))
}

/// Cancels one `tools.call` the host forwarded.
type OnCancel = Box<dyn FnOnce() + Send>;

pub(crate) struct Canceller(Mutex<Option<(oneshot::Sender<()>, Option<OnCancel>)>>);

impl Canceller {
    /// A canceller, and what resolves when it cancels.
    pub(crate) fn new() -> (Arc<Self>, Cancelled) {
        let (sender, receiver) = oneshot::channel();
        (
            Arc::new(Self(Mutex::new(Some((sender, None))))),
            Cancelled(Some(receiver.shared())),
        )
    }

    /// Cancels the call. Cancelling again, or a call that has ended, does
    /// nothing.
    pub(crate) fn cancel(&self) {
        let pending = lock(&self.0).take();
        if let Some((_signal, Some(end))) = pending {
            end();
        }
    }

    /// Register before entering Wasm. The caller may already have gone away.
    pub(crate) fn on_cancel(&self, end: OnCancel) {
        let mut pending = lock(&self.0);
        if let Some((_, callback)) = pending.as_mut() {
            *callback = Some(end);
        } else {
            drop(pending);
            end();
        }
    }
}

/// Held by whoever still waits for a call: its progress stream and its
/// result future, each with a clone. When the last one is dropped nobody
/// waits any more, and the call is cancelled.
pub(crate) struct Listening(Arc<Canceller>);

impl Listening {
    pub(crate) fn to(canceller: &Arc<Canceller>) -> Arc<Self> {
        Arc::new(Self(Arc::clone(canceller)))
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One store's task group. A fresh allocation per start separates reused
/// Wasmtime ids. A cancellation can still reach this group's children after
/// its last guest thread exits, even when the hook retained the resources.
#[derive(Clone, Default)]
pub(crate) struct CallGroup(Arc<Mutex<Started>>);

#[derive(Default)]
struct Started {
    forwarded: Option<(ToolCall, Stop)>,
    /// Whether the hook already passed the forwarded call on.
    passed: bool,
    /// Only an output middleware handling this update can relay it.
    progress_id: Option<String>,
    /// Set on a call of `prompt.ask`: why the user is asked.
    asks: Option<AskReason>,
    cancelled: bool,
    children: Vec<KillHandle>,
    calls: Vec<Weak<Canceller>>,
}

/// The permission to pass the exact call down from this task group.
/// Revoked when the host consumes the result, even before its waiter runs.
pub(crate) struct Forwarded(CallGroup);

impl Drop for Forwarded {
    fn drop(&mut self) {
        lock(&self.0.0).forwarded = None;
    }
}

impl CallGroup {
    pub(crate) fn relay_progress(&self, id: Option<String>) {
        lock(&self.0).progress_id = id;
    }

    pub(crate) fn relays(&self, id: &str) -> bool {
        lock(&self.0).progress_id.as_deref() == Some(id)
    }

    /// Marks the call as one that asks the user for `reason`.
    pub(crate) fn asks(&self, reason: AskReason) {
        lock(&self.0).asks = Some(reason);
    }

    /// Why the call asks the user, when it is one of `prompt.ask`.
    pub(crate) fn ask_reason(&self) -> Option<AskReason> {
        lock(&self.0).asks
    }

    pub(crate) fn enter(&self, call: ToolCall, end: Stop) -> Forwarded {
        let mut started = lock(&self.0);
        started.forwarded = Some((call, end));
        started.passed = false;
        drop(started);
        Forwarded(self.clone())
    }

    /// Whether `call` is the call forwarded into this hook, passed on for
    /// the first time. The gates judged it once, so it goes down once: the
    /// same call again is a new call, and is gated as the hook's own.
    pub(crate) fn pass(&self, call: &ToolCall) -> bool {
        let mut started = lock(&self.0);
        let forwarded = started.forwarded.as_ref().is_some_and(|(active, _)| active == call);
        forwarded && !std::mem::replace(&mut started.passed, true)
    }

    /// Whether `call` is the call forwarded into this hook.
    #[cfg(test)]
    fn contains(&self, call: &ToolCall) -> bool {
        lock(&self.0)
            .forwarded
            .as_ref()
            .is_some_and(|(active, _)| active == call)
    }

    pub(crate) fn cancelled(&self) -> bool {
        lock(&self.0).cancelled
    }

    fn track_child(&self, child: KillHandle) {
        let mut started = lock(&self.0);
        if started.cancelled {
            // A spawn can race the cancellation between checking and recording.
            child.kill();
        } else {
            started.children.retain(|child| !child.is_gone());
            started.children.push(child);
        }
    }

    pub(crate) fn track_call(&self, call: &Arc<Canceller>) {
        let mut started = lock(&self.0);
        if started.cancelled {
            drop(started);
            call.cancel();
        } else {
            started.calls.retain(|call| call.strong_count() > 0);
            started.calls.push(Arc::downgrade(call));
        }
    }

    /// Freeze the group before waking any guest code. A settled call no
    /// longer belongs to its readers, so dropping them cannot kill it.
    pub(crate) fn cancel(&self) -> Option<Vec<KillHandle>> {
        let mut started = lock(&self.0);
        started.forwarded.take()?;
        started.cancelled = true;
        let children = std::mem::take(&mut started.children);
        let calls = std::mem::take(&mut started.calls);
        drop(started);
        for call in calls.iter().filter_map(Weak::upgrade) {
            call.cancel();
        }
        Some(children)
    }
}

#[derive(Default)]
struct Record {
    current: Option<TaskGroupId>,
    groups: HashMap<TaskGroupId, CallGroup>,
}

/// The calls in flight in one hook's store. Cheap to clone.
#[derive(Clone, Default)]
pub(crate) struct Calls(Arc<Mutex<Record>>);

impl Calls {
    pub(crate) fn hook(&self) -> impl TaskGroupHook + use<> {
        Tracking(self.clone())
    }

    pub(crate) fn current(&self) -> Option<CallGroup> {
        let record = lock(&self.0);
        record.groups.get(&record.current?).cloned()
    }

    /// Why the call whose code runs now asks the user: as the host marked
    /// it, else a question.
    pub(crate) fn ask_reason(&self) -> AskReason {
        self.current()
            .and_then(|group| group.ask_reason())
            .unwrap_or(AskReason::Question)
    }

    pub(crate) fn group(&self, id: TaskGroupId) -> Option<CallGroup> {
        lock(&self.0).groups.get(&id).cloned()
    }

    pub(crate) fn track_child(&self, child: KillHandle) {
        if let Some(group) = self.current() {
            group.track_child(child);
        }
    }
}

/// Keeps a store's [`Calls`] in step with the task groups wasmtime runs.
/// Every method succeeds: an error would poison the store.
struct Tracking(Calls);

impl TaskGroupHook for Tracking {
    fn handle_start(&mut self, id: TaskGroupId) -> wasmtime::Result<()> {
        let mut record = lock(&self.0.0);
        record.groups.insert(id, CallGroup::default());
        Ok(())
    }

    fn handle_enter(&mut self, id: TaskGroupId) -> wasmtime::Result<()> {
        lock(&self.0.0).current = Some(id);
        Ok(())
    }

    fn handle_exit(&mut self, _id: TaskGroupId) -> wasmtime::Result<()> {
        lock(&self.0.0).current = None;
        Ok(())
    }

    fn handle_finish(&mut self, id: TaskGroupId) -> wasmtime::Result<()> {
        let mut record = lock(&self.0.0);
        record.groups.remove(&id);
        if record.current == Some(id) {
            record.current = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "lookup".to_string(),
            arguments: arguments.to_string(),
        }
    }

    #[test]
    fn a_call_is_in_flight_only_unchanged_and_until_its_forward_ends() {
        let in_flight = CallGroup::default();
        let (end, stopped) = stop();
        let forwarded = in_flight.enter(call("1", "{}"), end);
        assert!(!fired(&stopped));
        // Passed on once; the same call again is the hook's own.
        assert!(!in_flight.pass(&call("2", "{}")), "another id");
        assert!(in_flight.pass(&call("1", "{}")));
        assert!(!in_flight.pass(&call("1", "{}")), "a replay");
        assert!(in_flight.contains(&call("1", "{}")));
        assert!(
            !in_flight.contains(&call("1", r#"{"changed":true}"#)),
            "changed arguments"
        );
        assert!(!in_flight.contains(&call("2", "{}")), "another id");
        let mut renamed = call("1", "{}");
        renamed.name = "other".to_string();
        assert!(!in_flight.contains(&renamed), "another tool");
        drop(forwarded);
        assert!(fired(&stopped), "settlement stops progress immediately");
        assert!(!in_flight.contains(&call("1", "{}")), "no longer in flight");
    }

    #[test]
    fn identical_calls_in_flight_at_once_leave_one_at_a_time() {
        let in_flight = CallGroup::default();
        let other_group = CallGroup::default();
        let first = other_group.enter(call("1", "{}"), stop().0);
        let second = in_flight.enter(call("1", "{}"), stop().0);
        drop(first);
        assert!(in_flight.contains(&call("1", "{}")), "the second is still in flight");
        drop(second);
        assert!(!in_flight.contains(&call("1", "{}")));
        assert!(!other_group.contains(&call("1", "{}")));
    }

    fn fired(cancelled: &Cancelled) -> bool {
        cancelled.clone().fired().now_or_never().is_some()
    }

    #[test]
    fn cancelling_revokes_pass_through_and_covers_pending_and_late_calls() {
        let group = CallGroup::default();
        let call = ToolCall {
            id: "1".into(),
            name: "build".into(),
            arguments: "{}".into(),
        };
        let (end, stopped) = stop();
        let _guard = group.enter(call.clone(), end);
        let (first, pending) = Canceller::new();
        group.track_call(&first);
        assert!(group.cancel().is_some());
        assert!(fired(&pending));
        assert!(fired(&stopped));
        assert!(!group.contains(&call));
        let (second, late) = Canceller::new();
        group.track_call(&second);
        assert!(fired(&late));
    }

    #[test]
    fn a_call_is_cancelled_when_nobody_listens_any_more() {
        let (canceller, cancelled) = Canceller::new();
        let stream = Listening::to(&canceller);
        let future = Arc::clone(&stream);
        assert!(!fired(&cancelled));
        drop(stream);
        assert!(
            !fired(&cancelled),
            "the result is still awaited: dropping the progress alone cancels nothing"
        );
        drop(future);
        assert!(fired(&cancelled));
    }

    #[test]
    fn cancelling_twice_or_after_the_end_does_nothing() {
        let (canceller, mut cancelled) = Canceller::new();
        canceller.cancel();
        canceller.cancel();
        assert!(fired(&cancelled));
        drop(Listening::to(&canceller));
        assert!(fired(&cancelled));
        // Asking again after it fired is answered the same.
        assert!(cancelled.fired().now_or_never().is_some());
        assert!(cancelled.fired().now_or_never().is_some());
    }

    #[test]
    fn a_stop_fires_when_dropped() {
        let (stop, cancelled) = stop();
        assert!(!fired(&cancelled));
        drop(stop);
        assert!(fired(&cancelled));
    }
}
