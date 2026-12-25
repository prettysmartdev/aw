//! Offline test support for aw and for hooks, used only from `cargo test`.
//!
//! The hook harness lives in `aw_engine::harness` and is re-exported here.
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
//! the frontend would see; [`TestHome::run_reloading`] also writes its
//! hooks' manifest edits and reloads it as `aw run` would, listing each
//! reload the session offered ([`Offer`]). [`ScriptedTerminal`] stands in for the person at
//! the terminal, and [`FakeAnthropic`] and [`FakeOpenAi`] for the model
//! APIs, so aw's default components run offline. [`FakeMcp`] and the
//! `fake-mcp-stdio` program are MCP servers for `aw-mcp`, and
//! [`FakeRegistry`] is an OCI registry that components are fetched from.
//! [`FakeJournal`] is the service `aw-journal` records calls with.

mod home;
mod journal;
mod loopback;
pub mod mcp;
mod models;
pub mod openresponses;
mod registry;
mod reloads;
mod web;

pub use aw_engine::harness::{
    CaseOptions, CaseOutcome, Harness, HarnessError, LiveModel, Running, ScriptedTerminal, Transcript, find_cases,
    run_case,
};
pub use aw_engine::{EngineError, Key, hooks};
pub use home::{MANIFEST_HEADER, Run, TestHome, component, components_dir, fixture, hook, shared_cache_dir};
pub use journal::{FakeJournal, JournalAnswer, JournalRequest};
pub use loopback::{Reply, Request};
pub use mcp::FakeMcp;
pub use models::{FakeAnthropic, FakeOpenAi};
pub use registry::{FakeRegistry, Fault};
pub use reloads::{Offer, Offered};
pub use web::{FakeWeb, Page};
