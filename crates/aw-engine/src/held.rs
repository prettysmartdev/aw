//! What the host holds for one hook instance outside its memory cap.
//!
//! A value a hook passes to the host is lifted into host memory, where
//! `memory_mb` does not count it. Most are used and dropped within the call.
//! Three kinds wait for someone else, and a hook that keeps sending them
//! would grow aw's memory without growing its own: the arguments of its
//! calls to other hooks, until those answer; the model events it streams
//! to another hook, until that hook reads them; and the prompts of its
//! questions, until the user answers. Each is counted here per instance
//! and refused past its bound: the call that would pass it fails, and
//! nothing else does.

use std::sync::{Arc, Mutex, MutexGuard};

use aw_data::Limits;
use serde::Serialize;

use crate::bindings::types::HookError;
use crate::limits::transfer_bytes;
use crate::weight::{mebibytes, weight};

/// The most calls to other hooks one instance has in flight.
pub(crate) const MAX_CALLS: usize = 256;

/// The most one model event weighs when it crosses between hooks.
pub(crate) const MAX_MODEL_EVENT: usize = 4 << 20;

/// The most model events of one instance, by weight, wait to be read by
/// other hooks: more than a full relay of the largest events.
pub(crate) const MAX_RELAYED: usize = 128 << 20;

/// The most questions (`terminal.read-line`) of one instance wait for the
/// user.
pub(crate) const MAX_QUESTIONS: usize = 32;

/// The counts of one hook instance.
pub(crate) struct Held {
    hook: String,
    /// The most the arguments of the calls in flight weigh together.
    max_arguments: usize,
    counts: Mutex<Counts>,
}

#[derive(Default)]
struct Counts {
    calls: usize,
    arguments: usize,
    relayed: usize,
    questions: usize,
}

/// Something counted; dropping it ends that.
pub(crate) struct Holding {
    held: Arc<Held>,
    kind: Kind,
    bytes: usize,
}

#[derive(Clone, Copy)]
enum Kind {
    Call,
    Relayed,
    Question,
}

impl Held {
    /// The counts of a new instance of `hook` with `limits`. The arguments
    /// of its calls in flight may weigh twice what it may pass in one call,
    /// so the largest call a hook can make is never refused for another.
    pub(crate) fn new(hook: &str, limits: &Limits) -> Arc<Self> {
        Arc::new(Self {
            hook: hook.to_string(),
            max_arguments: transfer_bytes(limits).saturating_mul(2),
            counts: Mutex::new(Counts::default()),
        })
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn holding(self: &Arc<Self>, kind: Kind, bytes: usize) -> Holding {
        Holding {
            held: Arc::clone(self),
            kind,
            bytes,
        }
    }

    /// Counts a call to another hook with `params` until what is returned
    /// drops, or says why the call is refused.
    pub(crate) fn call<P: Serialize>(self: &Arc<Self>, params: &P) -> Result<Holding, HookError> {
        let bytes = weight(params);
        let mut counts = self.counts();
        if counts.calls >= MAX_CALLS {
            return Err(HookError::Failed(format!(
                "hook `{}` has {MAX_CALLS} calls to other hooks in flight, the most a hook may have at once",
                self.hook
            )));
        }
        let arguments = counts.arguments.saturating_add(bytes);
        if arguments > self.max_arguments {
            return Err(HookError::Failed(format!(
                "the calls hook `{}` has in flight to other hooks would carry more than {} MiB of arguments, the most its memory limit allows at once",
                self.hook,
                mebibytes(self.max_arguments)
            )));
        }
        counts.calls += 1;
        counts.arguments = arguments;
        Ok(self.holding(Kind::Call, bytes))
    }

    /// Counts a model event on its way to another hook until what is
    /// returned drops, or says why the event does not cross.
    pub(crate) fn relay<T: Serialize>(self: &Arc<Self>, event: &T) -> Result<Holding, HookError> {
        let bytes = weight(event);
        if bytes > MAX_MODEL_EVENT {
            return Err(HookError::Failed(format!(
                "hook `{}` sent a model event larger than {} MiB, the most one event carries between hooks",
                self.hook,
                mebibytes(MAX_MODEL_EVENT)
            )));
        }
        let mut counts = self.counts();
        let relayed = counts.relayed.saturating_add(bytes);
        if relayed > MAX_RELAYED {
            return Err(HookError::Failed(format!(
                "hook `{}` has more than {} MiB of model events waiting to be read by other hooks",
                self.hook,
                mebibytes(MAX_RELAYED)
            )));
        }
        counts.relayed = relayed;
        Ok(self.holding(Kind::Relayed, bytes))
    }

    /// Counts a question waiting for the user until what is returned
    /// drops, or says why it is not asked.
    pub(crate) fn question(self: &Arc<Self>) -> Result<Holding, String> {
        let mut counts = self.counts();
        if counts.questions >= MAX_QUESTIONS {
            return Err(format!(
                "hook `{}` has {MAX_QUESTIONS} questions waiting for the user, the most a hook may have at once",
                self.hook
            ));
        }
        counts.questions += 1;
        Ok(self.holding(Kind::Question, 0))
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        let mut counts = self.held.counts();
        match self.kind {
            Kind::Call => {
                counts.calls = counts.calls.saturating_sub(1);
                counts.arguments = counts.arguments.saturating_sub(self.bytes);
            }
            Kind::Relayed => counts.relayed = counts.relayed.saturating_sub(self.bytes),
            Kind::Question => counts.questions = counts.questions.saturating_sub(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(memory_mb: u32) -> Arc<Held> {
        Held::new(
            "flood",
            &Limits {
                memory_mb,
                call_timeout_ms: 1000,
            },
        )
    }

    fn failed(error: HookError) -> String {
        match error {
            HookError::Failed(message) => message,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn calls_in_flight_are_bounded_and_end_when_dropped() {
        let held = instance(256);
        let mut flying: Vec<Holding> = (0..MAX_CALLS).map(|_| held.call(&()).ok().unwrap()).collect();
        assert_eq!(
            failed(held.call(&()).err().unwrap()),
            "hook `flood` has 256 calls to other hooks in flight, the most a hook may have at once"
        );
        flying.pop();
        assert!(held.call(&()).is_ok(), "a call that ended makes room");
        flying.clear();
        assert_eq!(held.counts().calls, 0);
    }

    #[test]
    fn arguments_in_flight_are_bounded_by_the_memory_limit() {
        // 32 MiB at least in one call, so 64 MiB in flight.
        let held = instance(8);
        let big = "x".repeat(30 << 20);
        let first = held.call(&big).ok().unwrap();
        let second = held.call(&big).ok().unwrap();
        assert_eq!(
            failed(held.call(&big).err().unwrap()),
            "the calls hook `flood` has in flight to other hooks would carry more than 64 MiB of arguments, the most its memory limit allows at once"
        );
        assert!(held.call(&()).is_ok(), "a small call still passes");
        drop(first);
        assert!(held.call(&big).is_ok());
        drop(second);
        // At most 128 MiB in one call, however much memory the hook has.
        assert_eq!(instance(4096).max_arguments, 256 << 20);
    }

    #[test]
    fn a_model_event_is_bounded_and_so_is_what_waits() {
        let held = instance(256);
        let huge = "x".repeat(MAX_MODEL_EVENT);
        assert_eq!(
            failed(held.relay(&huge).err().unwrap()),
            "hook `flood` sent a model event larger than 4 MiB, the most one event carries between hooks"
        );
        let large = "x".repeat(MAX_MODEL_EVENT - 64);
        let waiting: Vec<Holding> = (0..MAX_RELAYED / MAX_MODEL_EVENT)
            .map(|_| held.relay(&large).ok().unwrap())
            .collect();
        assert!(waiting.len() > 17, "a full relay of the largest events fits");
        assert_eq!(
            failed(held.relay(&large).err().unwrap()),
            "hook `flood` has more than 128 MiB of model events waiting to be read by other hooks"
        );
        drop(waiting);
        assert!(held.relay(&large).is_ok());
        assert_eq!(held.counts().relayed, 0);
    }

    #[test]
    fn questions_waiting_are_bounded() {
        let held = instance(256);
        let mut asked: Vec<Holding> = (0..MAX_QUESTIONS).map(|_| held.question().ok().unwrap()).collect();
        assert_eq!(
            held.question().err().unwrap(),
            "hook `flood` has 32 questions waiting for the user, the most a hook may have at once"
        );
        asked.pop();
        assert!(held.question().is_ok());
    }
}
