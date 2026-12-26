//! Whether every tool call of the session is in the journal. Once one is
//! not, the driver tells the model of a failed call and goes on, so it is
//! the calls after it that must stop the run.
//!
//! One key of the hook's state, `lost`, holds `true` while tool calls run,
//! however many there are, and for good once the journal was lost around
//! one. So a new instance that finds it knows that a call began and never
//! reached the journal: the instance before it failed, or aw was killed
//! and the session is carried on.

use std::cell::Cell;
use std::rc::Rc;

const LOST: aw::State<bool> = aw::State::new("lost");

/// Clones share everything.
#[derive(Clone, Default)]
pub(crate) struct Kept(Rc<Tally>);

#[derive(Default)]
struct Tally {
    /// Nothing until the state was read, before the first call.
    lost: Cell<Option<bool>>,
    /// How many tool calls run.
    running: Cell<usize>,
}

/// A tool call that runs. Dropping it says that the call is over: its result
/// is stored, or the caller dropped the call.
pub(crate) struct Running(Kept);

impl Kept {
    /// Whether the journal was lost around a tool call, in this instance or
    /// an earlier one. Asked before every call.
    pub(crate) fn is_lost(&self) -> aw::Result<bool> {
        if let Some(lost) = self.0.lost.get() {
            return Ok(lost);
        }
        let lost = LOST.get()?.unwrap_or_default();
        self.0.lost.set(Some(lost));
        Ok(lost)
    }

    /// Notes that the journal was lost around a tool call.
    pub(crate) fn lose(&self) {
        if self.0.lost.replace(Some(true)) != Some(true)
            && let Err(error) = LOST.set(&true)
        {
            aw::log!(warn, "could not note that the journal was lost: {error}");
        }
    }

    /// Notes that a tool call is about to run.
    pub(crate) fn run(&self) -> aw::Result<Running> {
        let running = self.0.running.get();
        if running == 0 {
            LOST.set(&true)?;
        }
        self.0.running.set(running.saturating_add(1));
        Ok(Running(self.clone()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let Tally { lost, running } = &*self.0.0;
        running.set(running.get().saturating_sub(1));
        if running.get() == 0
            && lost.get() != Some(true)
            && let Err(error) = LOST.delete()
        {
            aw::log!(warn, "could not note that a tool call is over: {error}");
        }
    }
}
