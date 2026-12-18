//! Bounds on what a hook can make the host report without any grant: a
//! hook that logs, or is denied, in a loop costs the host a counter, not a
//! record for each try.

use std::time::{Duration, Instant};

/// At most `limit` events in each `window`, counted for one instance of a
/// hook. What does not fit is counted, so the host can say once how much
/// it left out.
#[derive(Debug)]
pub(crate) struct Burst {
    limit: u32,
    window: Duration,
    /// When the current window began; none before the first event.
    started: Option<Instant>,
    /// Events let through in the current window.
    passed: u32,
    /// Events held back that nothing has reported yet.
    held: u64,
}

/// Whether an event fits its [`Burst`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admit {
    /// It fits. `held` events before it did not and are unreported.
    Pass {
        /// How many were held back since the last report.
        held: u64,
    },
    /// It does not fit. `first` for the first one held back in its window.
    Hold {
        /// Whether nothing was held back in this window before.
        first: bool,
    },
}

impl Burst {
    pub(crate) const fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit,
            window,
            started: None,
            passed: 0,
            held: 0,
        }
    }

    /// Counts one event at `now`.
    pub(crate) fn admit(&mut self, now: Instant) -> Admit {
        let fresh = self
            .started
            .is_none_or(|started| now.saturating_duration_since(started) >= self.window);
        if fresh {
            self.started = Some(now);
            self.passed = 0;
        }
        if self.passed < self.limit {
            self.passed += 1;
            return Admit::Pass {
                held: std::mem::take(&mut self.held),
            };
        }
        // Held back in an earlier window and never reported: this is the
        // first of its own window only if that count was taken.
        let first = self.passed == self.limit;
        self.passed = self.limit.saturating_add(1);
        self.held = self.held.saturating_add(1);
        Admit::Hold { first }
    }

    /// The events held back that nothing has reported, which are reported
    /// now.
    pub(crate) fn take_held(&mut self) -> u64 {
        std::mem::take(&mut self.held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_passes_then_holds_until_the_window_ends() {
        let start = Instant::now();
        let mut burst = Burst::new(3, Duration::from_secs(1));
        for _ in 0..3 {
            assert_eq!(burst.admit(start), Admit::Pass { held: 0 });
        }
        assert_eq!(burst.admit(start), Admit::Hold { first: true });
        assert_eq!(burst.admit(start), Admit::Hold { first: false });
        assert_eq!(
            burst.admit(start + Duration::from_millis(999)),
            Admit::Hold { first: false }
        );
        // A new window: the next event passes and carries the count.
        assert_eq!(burst.admit(start + Duration::from_secs(1)), Admit::Pass { held: 3 });
        assert_eq!(burst.admit(start + Duration::from_secs(1)), Admit::Pass { held: 0 });
        assert_eq!(burst.take_held(), 0);
    }

    #[test]
    fn what_is_held_can_be_taken_at_the_end() {
        let start = Instant::now();
        let mut burst = Burst::new(1, Duration::from_secs(60));
        assert_eq!(burst.admit(start), Admit::Pass { held: 0 });
        assert_eq!(burst.admit(start), Admit::Hold { first: true });
        assert_eq!(burst.admit(start), Admit::Hold { first: false });
        assert_eq!(burst.take_held(), 2);
        assert_eq!(burst.take_held(), 0);
        // Each window says once that it holds back.
        assert_eq!(burst.admit(start + Duration::from_secs(60)), Admit::Pass { held: 0 });
        assert_eq!(
            burst.admit(start + Duration::from_secs(60)),
            Admit::Hold { first: true }
        );
    }
}
