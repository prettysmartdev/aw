//! Per-hook memory caps and per-call compute deadlines.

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

/// Classifies a trap: a broken limit, or any other trap.
pub(crate) fn failure_reason(error: &wasmtime::Error, limits: &Limits) -> FailureReason {
    let exceeded = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<LimitExceeded>())
        .copied();
    match exceeded {
        Some(LimitExceeded::Memory) => FailureReason::MemoryLimit {
            limit_mb: limits.memory_mb,
        },
        Some(LimitExceeded::Deadline) => FailureReason::Deadline {
            limit_ms: limits.call_timeout_ms,
        },
        None => FailureReason::Trap {
            detail: format!("{error:#}"),
        },
    }
}

/// Caps the total linear memory of one hook's store.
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
}

impl ResourceLimiter for MemoryCap {
    fn memory_growing(&mut self, current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        let used = self.used_bytes.saturating_sub(current).saturating_add(desired);
        if used > self.limit_bytes {
            return Err(LimitExceeded::Memory.into());
        }
        self.used_bytes = used;
        Ok(true)
    }

    fn table_growing(&mut self, _current: usize, _desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        Ok(true)
    }
}

/// Tracks how long a hook's own code has run during the current call.
///
/// Time spent waiting on the host, on other hooks or on the user does not
/// count: the clock runs only between entering WebAssembly and leaving it.
pub(crate) struct ComputeBudget {
    limit: Duration,
    used: Duration,
    running_since: Option<Instant>,
}

impl ComputeBudget {
    pub(crate) fn new(limit_ms: u64) -> Self {
        Self {
            limit: Duration::from_millis(limit_ms),
            used: Duration::ZERO,
            running_since: None,
        }
    }

    /// Starts the budget of a new call. Concurrent calls into one hook share
    /// the budget of the most recent.
    pub(crate) fn start_call(&mut self) {
        self.used = Duration::ZERO;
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

    /// Whether the current call has run for longer than the limit.
    pub(crate) fn exceeded(&self) -> bool {
        let running = self.running_since.map_or(Duration::ZERO, |since| since.elapsed());
        self.used + running > self.limit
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
        budget.start_call();
        assert!(!budget.exceeded());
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
    }
}
