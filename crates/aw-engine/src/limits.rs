//! Per-hook memory caps and per-call compute deadlines.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use aw_data::Limits;
use wasmtime::{CallHook, ResourceLimiter};

use crate::error::FailureReason;

/// The error a hook traps with when it breaks a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum LimitExceeded {
    #[error("memory limit exceeded")]
    Memory,
    #[error("call deadline exceeded")]
    Deadline,
}

/// The most handles one hook instance holds at once: its resources (files,
/// HTTP headers, requests and bodies, child processes), its streams and
/// futures, and its calls in flight. Wasmtime's default is 100,000.
pub(crate) const MAX_HANDLES: usize = 4096;

/// The most entries the host's table of one instance's resources has. A
/// resource can hold others that have no handle of their own (a request
/// its headers), so the table has room for more than [`MAX_HANDLES`].
pub(crate) const MAX_HOST_RESOURCES: usize = 2 * MAX_HANDLES;

/// The most entries wasmtime's table of one instance's tasks, streams and
/// futures has. Calls from other hooks take entries too, and those hooks
/// are bounded on their side ([`crate::held`]), so this is far above what
/// they can reach: it must never be another hook that fills it.
pub(crate) const MAX_ASYNC_ENTRIES: usize = 65_536;

/// The most one set of HTTP headers a hook builds takes, in bytes of host
/// memory, names, values and their bookkeeping together. Wasmtime's default
/// is 128 KiB. Headers a server sent are not counted.
pub(crate) const MAX_HTTP_FIELDS: usize = 32 * 1024;

/// The least and the most a hook may pass to the host in one call, in MiB,
/// whatever its memory limit: a 16 MiB state value or stdio line always
/// passes, and the most is wasmtime's default.
const TRANSFER_MB: (u32, u32) = (32, 128);

/// The most a hook with `limits` may pass to the host in one call, in MiB:
/// its memory limit, since it cannot hold more to pass, within
/// [`TRANSFER_MB`]. Without the bound a hook could pass one small buffer as
/// every element of a list, and have the host copy it far past the limit.
pub(crate) fn transfer_mb(limits: &Limits) -> u32 {
    limits.memory_mb.clamp(TRANSFER_MB.0, TRANSFER_MB.1)
}

/// [`transfer_mb`] in bytes.
pub(crate) fn transfer_bytes(limits: &Limits) -> usize {
    usize::try_from(transfer_mb(limits))
        .unwrap_or(usize::MAX)
        .saturating_mul(1 << 20)
}

/// What wasmtime says when a store has no room for another handle.
const HANDLE_LIMIT: &str = "store handle limit exceeded";

/// Whether `error` says a table of the store is full.
fn out_of_handles(error: &wasmtime::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<wasmtime::component::ResourceTableError>(),
            Some(wasmtime::component::ResourceTableError::Full)
        ) || cause.to_string().contains(HANDLE_LIMIT)
    })
}

/// Classifies a trap: a broken limit, or any other trap.
pub(crate) fn failure_reason(error: &wasmtime::Error, limits: &Limits) -> FailureReason {
    let exceeded = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<LimitExceeded>())
        .copied();
    let trap = error.chain().find_map(|cause| cause.downcast_ref::<wasmtime::Trap>());
    match exceeded {
        Some(LimitExceeded::Memory) => FailureReason::MemoryLimit {
            limit_mb: limits.memory_mb,
        },
        Some(LimitExceeded::Deadline) => FailureReason::Deadline {
            limit_ms: limits.call_timeout_ms,
        },
        None if trap == Some(&wasmtime::Trap::HostcallFuelExhausted) => FailureReason::TransferLimit {
            limit_mb: transfer_mb(limits),
        },
        None if out_of_handles(error) => FailureReason::HandleLimit { limit: MAX_HANDLES },
        None => FailureReason::Trap {
            detail: format!("{error:#}"),
        },
    }
}

/// The most bytes one table element can take: wasmtime 52 stores a
/// `funcref` as one pointer, a GC reference in four bytes and a
/// continuation as two words, and the limiter is not told which a table
/// holds, so every element counts as the largest.
const TABLE_ELEMENT_BYTES: usize = 2 * std::mem::size_of::<usize>();

/// Caps what one hook's store may allocate for WebAssembly: its linear
/// memories and its tables together.
pub(crate) struct MemoryCap {
    limit_bytes: usize,
    used_bytes: usize,
}

impl MemoryCap {
    pub(crate) fn new(limit_mb: u32) -> Self {
        Self {
            limit_bytes: usize::try_from(limit_mb).unwrap_or(usize::MAX).saturating_mul(1 << 20),
            used_bytes: 0,
        }
    }

    /// Grows the count from `current` to `desired` bytes, or fails when the
    /// store would pass its cap.
    fn grow(&mut self, current: usize, desired: usize) -> wasmtime::Result<bool> {
        let used = self.used_bytes.saturating_sub(current).saturating_add(desired);
        if used > self.limit_bytes {
            return Err(LimitExceeded::Memory.into());
        }
        self.used_bytes = used;
        Ok(true)
    }
}

impl ResourceLimiter for MemoryCap {
    fn memory_growing(&mut self, current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        self.grow(current, desired)
    }

    fn table_growing(&mut self, current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        self.grow(
            current.saturating_mul(TABLE_ELEMENT_BYTES),
            desired.saturating_mul(TABLE_ELEMENT_BYTES),
        )
    }
}

/// Identifies one call in a [`ComputeBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CallId(u64);

/// Tracks how long a hook's own code has run during each call.
///
/// Time spent waiting on the host, on other hooks or on the user does not
/// count: the clock runs only between entering WebAssembly and leaving it.
///
/// Calls into one instance run concurrently, and wasmtime reports when the
/// store enters and leaves WebAssembly, not for which call, so a call's
/// compute is not told apart from the others'. Each call is charged with
/// everything the store computes while it is in flight, which bounds its
/// own compute from above: a call that computes past the limit always
/// fails, and a new call never gives an older one more time. With no call
/// in flight, what the store computes (its background tasks) is bounded
/// the same way from the end of the last call.
pub(crate) struct ComputeBudget {
    limit: Duration,
    /// Compute so far, not counting the stretch running now.
    used: Duration,
    running_since: Option<Instant>,
    next: u64,
    /// The calls in flight, by id, with `used` when each started. Ids grow
    /// with time, so the first is the oldest.
    calls: BTreeMap<CallId, Duration>,
    /// `used` when the last call ended.
    idle_since: Duration,
}

impl ComputeBudget {
    pub(crate) fn new(limit_ms: u64) -> Self {
        Self {
            limit: Duration::from_millis(limit_ms),
            used: Duration::ZERO,
            running_since: None,
            next: 0,
            calls: BTreeMap::new(),
            idle_since: Duration::ZERO,
        }
    }

    /// Compute so far, the stretch running now included.
    fn total(&self) -> Duration {
        self.used + self.running_since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// Starts the budget of a new call, leaving those of the calls in
    /// flight as they are.
    pub(crate) fn start_call(&mut self) -> CallId {
        let id = CallId(self.next);
        self.next += 1;
        self.calls.insert(id, self.total());
        id
    }

    /// Ends call `id`'s budget.
    pub(crate) fn end_call(&mut self, id: CallId) {
        self.calls.remove(&id);
        if self.calls.is_empty() {
            self.idle_since = self.total();
        }
    }

    /// Records a transition between host and guest code.
    pub(crate) fn observe(&mut self, transition: CallHook) {
        if transition.entering_host() {
            if let Some(since) = self.running_since.take() {
                self.used += since.elapsed();
            }
        } else {
            self.running_since.get_or_insert_with(Instant::now);
        }
    }

    /// Whether a call in flight, or the store with none, has run for
    /// longer than the limit.
    pub(crate) fn exceeded(&self) -> bool {
        let start = self.calls.values().next().copied().unwrap_or(self.idle_since);
        self.total().saturating_sub(start) > self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_cap_counts_every_memory() {
        let mut cap = MemoryCap::new(1);
        assert!(cap.memory_growing(0, 512 << 10, None).unwrap());
        assert!(cap.memory_growing(0, 512 << 10, None).unwrap());
        let error = cap.memory_growing(512 << 10, (512 << 10) + 1, None).unwrap_err();
        assert_eq!(error.downcast_ref::<LimitExceeded>(), Some(&LimitExceeded::Memory));
    }

    #[test]
    fn tables_count_against_the_memory_cap() {
        let mut cap = MemoryCap::new(1);
        let elements = (1 << 20) / TABLE_ELEMENT_BYTES;
        assert!(cap.table_growing(0, elements / 2, None).unwrap());
        assert!(cap.memory_growing(0, 256 << 10, None).unwrap());
        let error = cap.table_growing(elements / 2, elements, None).unwrap_err();
        assert_eq!(error.downcast_ref::<LimitExceeded>(), Some(&LimitExceeded::Memory));
        assert!(cap.table_growing(elements / 2, elements / 2 + 1000, None).unwrap());
        let huge = cap.table_growing(0, usize::MAX, Some(usize::MAX)).unwrap_err();
        assert_eq!(huge.downcast_ref::<LimitExceeded>(), Some(&LimitExceeded::Memory));
    }

    #[test]
    fn budget_counts_only_guest_time() {
        // Wide margins: sleeps overshoot on loaded CI runners.
        let mut budget = ComputeBudget::new(200);
        budget.observe(CallHook::CallingWasm);
        std::thread::sleep(Duration::from_millis(10));
        budget.observe(CallHook::CallingHost);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!budget.exceeded());
        budget.observe(CallHook::ReturningFromHost);
        std::thread::sleep(Duration::from_millis(250));
        assert!(budget.exceeded());
        budget.observe(CallHook::ReturningFromWasm);
        let call = budget.start_call();
        assert!(!budget.exceeded());
        budget.end_call(call);
        assert!(!budget.exceeded());
    }

    /// Runs the guest for `millis`, as the store's call hooks report it.
    fn compute(budget: &mut ComputeBudget, millis: u64) {
        budget.observe(CallHook::CallingWasm);
        std::thread::sleep(Duration::from_millis(millis));
        budget.observe(CallHook::ReturningFromWasm);
    }

    #[test]
    fn a_long_call_times_out_while_other_calls_keep_arriving() {
        // Wide margins: sleeps overshoot on loaded CI runners.
        let mut budget = ComputeBudget::new(500);
        let long = budget.start_call();
        for _ in 0..6 {
            let short = budget.start_call();
            compute(&mut budget, 100);
            budget.end_call(short);
        }
        assert!(budget.exceeded(), "new calls never give the long call more time");
        budget.end_call(long);
        assert!(!budget.exceeded(), "the next call has a budget of its own");
        let next = budget.start_call();
        compute(&mut budget, 20);
        assert!(!budget.exceeded());
        budget.end_call(next);
    }

    #[test]
    fn the_oldest_call_in_flight_sets_the_budget() {
        let mut budget = ComputeBudget::new(1000);
        let first = budget.start_call();
        compute(&mut budget, 700);
        let second = budget.start_call();
        compute(&mut budget, 400);
        assert!(budget.exceeded(), "the first call is past its limit");
        budget.end_call(first);
        assert!(!budget.exceeded(), "the second has run for 400 ms of its own");
        budget.end_call(second);
        compute(&mut budget, 1100);
        assert!(
            budget.exceeded(),
            "background work with no call in flight is bounded too"
        );
    }

    #[test]
    fn traps_are_classified() {
        let limits = Limits {
            memory_mb: 8,
            call_timeout_ms: 100,
        };
        let memory = wasmtime::Error::from(LimitExceeded::Memory).context("wasm trap");
        assert_eq!(
            failure_reason(&memory, &limits),
            FailureReason::MemoryLimit { limit_mb: 8 }
        );
        let deadline = wasmtime::Error::from(LimitExceeded::Deadline);
        assert_eq!(
            failure_reason(&deadline, &limits),
            FailureReason::Deadline { limit_ms: 100 }
        );
        let other = wasmtime::Error::msg("unreachable");
        assert!(matches!(failure_reason(&other, &limits), FailureReason::Trap { .. }));
        let transfer = wasmtime::Error::from(wasmtime::Trap::HostcallFuelExhausted).context("in a call");
        assert_eq!(
            failure_reason(&transfer, &limits),
            FailureReason::TransferLimit { limit_mb: 32 }
        );
        let handles = wasmtime::Error::msg("cannot allocate another handle: store handle limit exceeded");
        assert_eq!(
            failure_reason(&handles, &limits),
            FailureReason::HandleLimit { limit: MAX_HANDLES }
        );
        let table = wasmtime::Error::from(wasmtime::component::ResourceTableError::Full);
        assert_eq!(
            failure_reason(&table, &limits),
            FailureReason::HandleLimit { limit: MAX_HANDLES }
        );
    }

    #[test]
    fn one_call_passes_as_much_as_the_memory_limit_within_bounds() {
        let limit = |memory_mb| {
            transfer_mb(&Limits {
                memory_mb,
                call_timeout_ms: 1,
            })
        };
        assert_eq!(limit(1), 32, "a 16 MiB value always passes");
        assert_eq!(limit(64), 64);
        assert_eq!(limit(256), 128);
        assert_eq!(limit(4096), 128, "never more than wasmtime's default");
    }
}
