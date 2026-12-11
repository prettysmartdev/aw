//! Write aw hooks in Rust.
//!
//! An aw agent is made of hooks: WebAssembly components that each implement
//! one step of the agent loop. This crate is the only thing a hook needs: one
//! trait per hook kind, a macro that exports it, typed config, state, logging
//! and helpers for HTTP model providers. You never touch the generated WIT
//! bindings.
//!
//! The crate is published as `aw-sdk` and imported as `aw`:
//!
//! ```toml
//! [lib]
//! crate-type = ["cdylib"]
//!
//! [dependencies]
//! aw-sdk = "0.1"
//! serde = { version = "1", features = ["derive"] }
//! ```
//!
//! A complete gate hook:
//!
//! ```
//! use aw::prelude::*;
//!
//! /// Refuses every tool call that would delete something.
//! #[derive(serde::Deserialize)]
//! struct NoDelete;
//!
//! #[aw::hook]
//! impl Gate for NoDelete {
//!     async fn check(&self, request: CheckRequest, next: &Next<Self>) -> aw::Result<Decision> {
//!         if request.call.name.contains("delete") {
//!             return Ok(Decision::Deny("deleting is not allowed here".into()));
//!         }
//!         next.check(request).await
//!     }
//! }
//! ```
//!
//! Build it with `cargo build --release --target wasm32-wasip3` and add it to
//! a manifest as a `gate` hook.
//!
//! # Hook kinds
//!
//! | Kind | Trait | Call the kind's stack from another hook |
//! |---|---|---|
//! | `driver` | [`Driver`] | — |
//! | `input` | [`Input`] | [`input::next`] |
//! | `context` | [`Context`] | [`context::prepare`] |
//! | `model` | [`Model`] | [`model::complete`] |
//! | `tools` | [`Tools`], usually through [`macro@tools`] | [`tools::list`], [`tools::call`] |
//! | `gate` | [`Gate`] | [`gate::check`] |
//! | `prompt` | [`Prompt`] | [`prompt::ask`] |
//! | `output` | [`Output`] | [`output::render`], [`output::show_tool`] |
//! | `lifecycle` | [`Lifecycle`] | [`lifecycle::notify`] |
//!
//! [`macro@hook`] on the trait impl exports it. A hook whose methods take
//! `next: &Next<Self>` and call it is middleware; one that leaves `next` out
//! is the end of its stack.
//!
//! # The hook's value
//!
//! Each hook type is created once per component instance by [`Init`], which
//! every `Deserialize` type gets from the hook's manifest config: a hook is
//! usually just its config struct, with [`Secret`] for keys the host
//! resolves. Anything that must survive the component being replaced belongs
//! in [`State`], and the conversation is in [`Conversation`].

// Hooks run on a single thread, so the futures of hook traits never need to
// be `Send`.
#![allow(async_fn_in_trait)]

// The macros name this crate `::aw`, also in its own tests.
extern crate self as aw;

mod bindings;
mod config;
mod conversation;
mod error;
mod events;
mod init;
mod next;
mod provider;
mod state;
mod time;
mod types;

pub mod anthropic;
pub mod context;
pub mod driver;
pub mod fs;
pub mod gate;
pub mod http;
pub mod input;
pub mod lifecycle;
pub mod log;
pub mod model;
pub mod openai;
pub mod output;
pub mod process;
pub mod prompt;
pub mod sse;
pub mod terminal;
pub mod tools;

pub use aw_sdk_macros::{hook, tools};
pub use config::{Secret, config};
pub use context::Context;
pub use conversation::Conversation;
pub use driver::Driver;
pub use error::{Error, Result};
pub use events::{Closed, EventSender, Events};
pub use gate::Gate;
pub use init::Init;
pub use input::Input;
pub use lifecycle::Lifecycle;
pub use model::Model;
pub use next::Next;
pub use output::Output;
pub use prompt::Prompt;
pub use state::State;
pub use time::sleep;
pub use tools::Tools;
pub use types::{
    Blob, CheckRequest, Choice, Custom, Decision, LifecycleEvent, Message, ModelEvent, Part, Question, Rendered,
    Request, ResultPart, Role, StopReason, Thinking, ToolActivity, ToolCall, ToolRefusal, ToolResult, ToolRun,
    ToolSpec, Usage,
};

/// Runs `future` as a separate task of the component, for work that outlives
/// the call that started it, such as producing [`Events`].
pub fn spawn(future: impl Future<Output = ()> + 'static) {
    wit_bindgen::spawn_local(future);
}

/// Everything most hooks use: the hook traits, [`Next`], [`Events`] and the
/// types they exchange.
pub mod prelude {
    pub use crate::{
        CheckRequest, Context, Decision, Driver, Events, Gate, Input, Lifecycle, LifecycleEvent, Message, Model,
        ModelEvent, Next, Output, Part, Prompt, Question, Rendered, Request, ResultPart, Role, StopReason,
        ToolActivity, ToolCall, ToolResult, ToolSpec, Tools,
    };
}

// The README's hook example compiles as a doctest.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct ReadmeExample;

/// What the macros expand to. Not public API.
#[doc(hidden)]
pub mod __private {
    pub use serde_json::json;
    pub use wit_bindgen::StreamReader;

    pub use crate::bindings::exports;
}

/// Exports `$hook` as a hook of kind `$kind`. `#[aw::hook]` and
/// `#[aw::tools]` expand to it.
#[doc(hidden)]
#[macro_export]
macro_rules! __export {
    (Driver, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::driver::exports::aw::hooks::driver::Guest for Export {
                async fn run() -> $crate::Result<()> {
                    $crate::driver::export::run::<$hook>().await
                }
            }
            $crate::__private::exports::driver::export_driver!(Export with_types_in $crate::__private::exports::driver);
        };
    };
    (Input, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::input::exports::aw::hooks::input::Guest for Export {
                async fn next() -> $crate::Result<::core::option::Option<$crate::Message>> {
                    $crate::input::export::next::<$hook>().await
                }
            }
            $crate::__private::exports::input::export_input!(Export with_types_in $crate::__private::exports::input);
        };
    };
    (Context, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::context::exports::aw::hooks::context::Guest for Export {
                async fn prepare(req: $crate::Request) -> $crate::Result<$crate::Request> {
                    $crate::context::export::prepare::<$hook>(req).await
                }
            }
            $crate::__private::exports::context::export_context!(Export with_types_in $crate::__private::exports::context);
        };
    };
    (Model, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::model::exports::aw::hooks::model::Guest for Export {
                async fn complete(req: $crate::Request) -> $crate::__private::StreamReader<$crate::ModelEvent> {
                    $crate::model::export::complete::<$hook>(req).await
                }
            }
            $crate::__private::exports::model::export_model!(Export with_types_in $crate::__private::exports::model);
        };
    };
    (Tools, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::tools::exports::aw::hooks::tools::Guest for Export {
                async fn list() -> $crate::Result<::std::vec::Vec<$crate::ToolSpec>> {
                    $crate::tools::export::list::<$hook>().await
                }
                async fn call(call: $crate::ToolCall) -> $crate::Result<$crate::ToolResult> {
                    $crate::tools::export::call::<$hook>(call).await
                }
            }
            $crate::__private::exports::tools::export_tools!(Export with_types_in $crate::__private::exports::tools);
        };
    };
    (Gate, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::gate::exports::aw::hooks::gate::Guest for Export {
                async fn check(request: $crate::CheckRequest) -> $crate::Result<$crate::Decision> {
                    $crate::gate::export::check::<$hook>(request).await
                }
            }
            $crate::__private::exports::gate::export_gate!(Export with_types_in $crate::__private::exports::gate);
        };
    };
    (Prompt, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::prompt::exports::aw::hooks::prompt::Guest for Export {
                async fn ask(question: $crate::Question) -> $crate::Result<::std::string::String> {
                    $crate::prompt::export::ask::<$hook>(question).await
                }
            }
            $crate::__private::exports::prompt::export_prompt!(Export with_types_in $crate::__private::exports::prompt);
        };
    };
    (Output, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::output::exports::aw::hooks::output::Guest for Export {
                async fn render(
                    events: $crate::__private::StreamReader<$crate::ModelEvent>,
                ) -> $crate::Result<$crate::Rendered> {
                    $crate::output::export::render::<$hook>(events).await
                }
                async fn show_tool(activity: $crate::ToolActivity) -> $crate::Result<()> {
                    $crate::output::export::show_tool::<$hook>(activity).await
                }
            }
            $crate::__private::exports::output::export_output!(Export with_types_in $crate::__private::exports::output);
        };
    };
    (Lifecycle, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::lifecycle::exports::aw::hooks::lifecycle::Guest for Export {
                async fn notify(event: $crate::LifecycleEvent) -> $crate::Result<()> {
                    $crate::lifecycle::export::notify::<$hook>(event).await
                }
            }
            $crate::__private::exports::lifecycle::export_lifecycle!(Export with_types_in $crate::__private::exports::lifecycle);
        };
    };
}
