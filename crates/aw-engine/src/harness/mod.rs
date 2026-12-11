//! The hook test harness.
//!
//! [`Harness`] runs one hook in-process against scripted neighbours: a
//! model replaying a [`Transcript`], tools that return what a test case
//! says, a gate that allows every call, and a [`ScriptedTerminal`] standing
//! in for the person at the terminal. [`run_case`] runs a hook crate's test
//! case files and compares the record of every call with a golden file.
//! `aw test` and `aw inspect` are built on it; hook authors reach it from
//! `cargo test` through `aw-test`, which re-exports it.

mod case;
mod ends;
mod error;
mod run;
mod terminal;
mod transcript;

pub use case::{CaseOptions, CaseOutcome, find_cases, run_case};
pub use error::HarnessError;
pub use run::{Harness, LiveModel, Running};
pub use terminal::ScriptedTerminal;
pub use transcript::Transcript;
