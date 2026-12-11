//! Test harness for aw and for hooks.
//!
//! [`Harness`] runs one hook in-process against scripted neighbours: a
//! model replaying a [`Transcript`], tools that return what a test case
//! says, a gate that allows every call. [`run_case`] runs a hook crate's
//! test case files and compares the record of every call with a golden
//! file; `aw test` is built on it.
//!
//! For aw's own tests, [`TestHome`] is a temporary directory holding an aw
//! home, a working directory and a user home, so no test touches the real
//! ones. [`fixture`] finds the fixture components `make guest` builds, and
//! [`TestHome::run`] runs a manifest's session in-process, recording what
//! the frontend would see. [`ScriptedTerminal`] stands in for the person at
//! the terminal and [`FakeAnthropic`] for the Anthropic API, so aw's
//! default components run offline.

mod anthropic;
mod case;
mod ends;
mod error;
mod harness;
mod home;
mod terminal;
mod transcript;

pub use anthropic::{FakeAnthropic, Reply, Request};
pub use aw_engine::{EngineError, Key, hooks};
pub use case::{CaseOptions, CaseOutcome, find_cases, run_case};
pub use error::HarnessError;
pub use harness::{Harness, LiveModel, Running};
pub use home::{MANIFEST_HEADER, Run, TestHome, component, fixture, hook};
pub use terminal::ScriptedTerminal;
pub use transcript::Transcript;
