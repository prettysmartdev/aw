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
//! | `input` | [`Input`] | [`input::next`], [`input::take_waiting`], [`input::waiting`] |
//! | `context` | [`Context`] | [`context::prepare`] |
//! | `model` | [`Model`] | [`model::complete`] |
//! | `tools` | [`Tools`], usually through [`macro@tools`] | [`tools::list`], [`tools::call`], [`driver::run_tool`] |
//! | `gate` | [`Gate`] | [`gate::check`], from a gate that wraps others (the host asks the gates on every [`tools::call`]) |
//! | `prompt` | [`Prompt`] | [`prompt::ask`] |
//! | `output` | [`Output`] | [`output::render`], [`output::notify`] |
//!
//! [`macro@hook`] on the trait impl exports it. A hook whose methods take
//! `next: &Next<Self>` and call it is middleware; one that leaves `next` out
//! is the end of its stack.
//!
//! One component may implement several kinds, such as [`Output`] and
//! [`Prompt`]: each `#[aw::hook]` impl exports one. A manifest entry joins
//! every stack its component exports, as one instance, unless its `kind`
//! narrows it.
//!
//! # Types
//!
//! The types hooks exchange, such as [`Message`] and [`Request`], belong to
//! this crate rather than to the generated WIT bindings. They are
//! `#[non_exhaustive]`: build them with their constructors and `with_`
//! methods, and give a `match` on their enums a `_` arm, so a later minor
//! version can add to them without breaking your hook.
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
mod config_shape;
mod conversation;
mod convert;
mod error;
mod events;
mod init;
mod next;
mod progress;
mod state;
mod time;
mod types;

pub mod commands;
pub mod context;
pub mod display;
pub mod driver;
pub mod fs;
pub mod gate;
pub mod http;
pub mod input;
pub mod log;
pub mod manifest;
pub mod model;
pub mod output;
pub mod process;
pub mod prompt;
pub mod provider;
pub mod sse;
pub mod status;
pub mod stdio;
pub mod terminal;
pub mod tools;
pub mod turn;

/// `#[derive(aw::Config)]` on a hook's config struct declares every key it
/// reads, with its type, doc comment, default and whether it is required.
/// aw checks a manifest's config against the declaration before the hook
/// starts, and `aw:host/manifest.available` tells the model how to write
/// it:
///
/// ```
/// #[derive(serde::Deserialize, aw::Config)]
/// #[serde(deny_unknown_fields)]
/// struct Fetcher {
///     /// The API key, from a secret.
///     api_key: aw::Secret<String>,
///     /// How long one request may take, in milliseconds.
///     #[serde(default = "timeout_ms")]
///     #[config(default = 30000)]
///     timeout_ms: u64,
///     /// Methods the model may use.
///     #[serde(default)]
///     #[config(one_of = ["GET", "POST"], default = "GET")]
///     method: Method,
///     /// The directory files go to; by default the first granted one.
///     dir: Option<String>,
/// }
/// # #[derive(serde::Deserialize, Default)]
/// # enum Method { #[default] GET, POST }
/// fn timeout_ms() -> u64 {
///     30_000
/// }
/// ```
///
/// A default that serde reads from a function must be said, since the
/// derive cannot read the function:
///
/// ```compile_fail
/// #[derive(serde::Deserialize, aw::Config)]
/// #[serde(deny_unknown_fields)]
/// struct Quiet {
///     /// How long one request may take.
///     #[serde(default = "timeout_ms")]
///     timeout_ms: u64,
/// }
/// # fn timeout_ms() -> u64 { 1 }
/// ```
/// Top-level config must refuse unknown keys:
///
/// ```compile_fail
/// #[derive(serde::Deserialize, aw::Config)]
/// struct Open {
///     /// A name.
///     name: String,
/// }
/// ```
pub use aw_sdk_macros::Config;
/// Describes a nested config struct or a unit enum. See [trait@ConfigShape].
pub use aw_sdk_macros::ConfigShape;
/// `#[derive(aw::Settings)]` on a hook's config struct declares the fields
/// marked `#[setting(…)]` as settings, which flags and slash commands can
/// set:
///
/// ```
/// #[derive(serde::Deserialize, aw::Settings)]
/// struct Llm {
///     /// The model to use.
///     #[setting(flag, runtime, command = "model", values = models)]
///     model: String,
///     /// How hard the model thinks.
///     #[setting(flag, runtime, one_of = ["low", "high"], default = "low")]
///     effort: String,
///     api_key: aw::Secret<String>,
/// }
/// ```
///
/// A [`Secret`] field cannot be a setting: it is read from the manifest
/// only.
///
/// ```compile_fail
/// #[derive(serde::Deserialize, aw::Settings)]
/// struct Leaky {
///     #[setting(flag)]
///     api_key: aw::Secret<String>,
/// }
/// ```
pub use aw_sdk_macros::Settings;
/// `#[aw::commands]` on an impl block whose methods are slash commands:
///
/// ```
/// use aw::commands::Outcome;
///
/// #[derive(serde::Deserialize)]
/// struct Dream;
///
/// #[aw::commands]
/// impl Dream {
///     /// Asks the agent to think freely about a topic.
///     #[command(args = "<topic>")]
///     async fn dream(&self, args: &str) -> aw::Result<Outcome> {
///         Ok(Outcome::submit(format!("Think freely about {args}.")))
///     }
/// }
/// ```
pub use aw_sdk_macros::commands;
/// `#[aw::hook]` on a hook that asks for permissions:
///
/// ```
/// use aw::prelude::*;
///
/// /// Answers from a fixed service.
/// #[derive(serde::Deserialize)]
/// struct Oracle;
///
/// #[aw::hook(permissions(http = ["oracle.example.com:443"], env = ["LANG"]))]
/// impl Model for Oracle {
///     async fn complete(&self, _req: Request) -> aw::Result<Events> {
///         Ok(Events::new([ModelEvent::TextDelta("42".into()), ModelEvent::Stop(StopReason::EndTurn)]))
///     }
/// }
/// ```
///
/// A middleware that must see every call of its stack asks to be the
/// `outermost` of it, which `aw check` warns about when a manifest puts
/// another hook above it:
///
/// ```
/// use aw::prelude::*;
///
/// /// Logs every completion.
/// #[derive(serde::Deserialize)]
/// struct Watch;
///
/// #[aw::hook(outermost)]
/// impl Model for Watch {
///     async fn complete(&self, req: Request, next: &Next<Self>) -> aw::Result<Events> {
///         aw::log!(info, "a completion of {} messages", req.messages.len());
///         Ok(next.complete(req).await)
///     }
/// }
/// ```
///
/// A hook that asks for nothing:
///
/// ```
/// use aw::prelude::*;
///
/// /// Answers every question with its default.
/// #[derive(serde::Deserialize)]
/// struct Defaults;
///
/// #[aw::hook]
/// impl Prompt for Defaults {
///     async fn ask(&self, question: Question) -> aw::Result<String> {
///         question.default_key.ok_or(aw::Error::Unsupported)
///     }
/// }
/// ```
pub use aw_sdk_macros::hook;
/// `#[aw::tools]` on a tools hook:
///
/// ```
/// use aw::prelude::*;
///
/// #[derive(serde::Deserialize)]
/// struct Clock;
///
/// #[derive(serde::Deserialize, schemars::JsonSchema)]
/// struct Zone {
///     /// Hours east of UTC.
///     offset: i8,
/// }
///
/// #[aw::tools]
/// impl Clock {
///     /// Says which hour of the day it is in a time zone.
///     #[effect(pure)]
///     fn hour(&self, zone: Zone, progress: aw::Progress) -> Result<String, String> {
///         progress.status("Checking the time");
///         let utc = 12;
///         Ok(format!("{}:00", (utc + i32::from(zone.offset)).rem_euclid(24)))
///     }
/// }
/// ```
///
/// An effect is [`pure`](Effect::Pure), [`idempotent`](Effect::Idempotent) or
/// [`once`](Effect::Once); any other word does not compile:
///
/// ```compile_fail
/// # #[derive(serde::Deserialize)]
/// # struct Clock;
/// #[aw::tools]
/// impl Clock {
///     /// Says it is noon.
///     #[effect(sometimes)]
///     fn noon(&self) -> Result<String, String> {
///         Ok("12:00".to_string())
///     }
/// }
/// ```
pub use aw_sdk_macros::tools;

pub use commands::Commands;
pub use config::{Secret, config};
pub use config_shape::ConfigShape;
pub use context::Context;
pub use conversation::Conversation;
pub use driver::{Completion, Driver, ToolOutcome};
pub use error::{Error, Result};
pub use events::{Closed, EventSender, Events};
pub use gate::Gate;
pub use init::Init;
pub use input::Input;
pub use model::Model;
pub use next::Next;
pub use output::Output;
pub use progress::Progress;
pub use prompt::Prompt;
pub use state::State;
pub use time::sleep;
pub use tools::Tools;
pub use types::{
    Blob, CheckRequest, Choice, Custom, Deadline, Decision, Effect, Event, Ext, Message, ModelEvent, ModelInfo,
    OutputStream, Part, Pricing, Question, Request, ResultPart, Role, StopReason, Thinking, ToolActivity, ToolCall,
    ToolOutput, ToolProgress, ToolRefusal, ToolResult, ToolRun, ToolSpec, ToolUpdate, Usage, ext_get,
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
        CheckRequest, Completion, Context, Deadline, Decision, Driver, Event, Events, Gate, Input, Message, Model,
        ModelEvent, ModelInfo, Next, Output, OutputStream, Part, Progress, Prompt, Question, Request, ResultPart, Role,
        StopReason, ToolActivity, ToolCall, ToolOutcome, ToolOutput, ToolProgress, ToolResult, ToolSpec, ToolUpdate,
        Tools,
    };
}

// The README's hook example compiles as a doctest.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct ReadmeExample;

/// What the macros expand to. Not public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::config_shape::{ConfigTy, Entry, config_json, config_len, config_section};
    pub use serde_json::json;
    pub use wit_bindgen::StreamReader;

    pub use crate::bindings::exports;
    pub use crate::bindings::types as wit;

    /// Whether the default serde reads for config key `key` is the one
    /// `#[derive(aw::Config)]` declares, as JSON: the test the derive
    /// writes for each key whose default comes from a function. Only tests
    /// call it, so it panics with the mismatch.
    #[allow(clippy::panic)]
    pub fn check_config_default<T: serde::Serialize>(key: &str, value: &T, declared: &str) {
        let value = serde_json::to_value(value);
        let declared: Result<serde_json::Value, _> = serde_json::from_str(declared);
        match (value, declared) {
            (Ok(value), Ok(declared)) if value == declared => {}
            (value, declared) => panic!(
                "config key `{key}`: serde's default is {value:?}, but `#[config(default = …)]` says {declared:?}"
            ),
        }
    }
}

/// Exports a hand-written [`Commands`] implementation: for commands known
/// only at run time, such as one per file in a directory, which
/// [`macro@commands`] cannot list. A component exports one set of commands.
///
/// ```
/// use aw::commands::{CommandSpec, Outcome};
///
/// #[derive(serde::Deserialize)]
/// struct Notes;
///
/// impl aw::Commands for Notes {
///     async fn list(&self) -> aw::Result<Vec<CommandSpec>> {
///         Ok(vec![CommandSpec::new("today", "Shows today's notes")])
///     }
///
///     async fn invoke(&self, name: &str, _args: &str) -> aw::Result<Outcome> {
///         match name {
///             "today" => Ok(Outcome::done("no notes yet")),
///             _ => Err(aw::Error::InvalidInput(format!("there is no command /{name}"))),
///         }
///     }
/// }
///
/// aw::export_commands!(Notes);
/// ```
#[macro_export]
macro_rules! export_commands {
    ($hook:ty) => {
        $crate::__export!(Commands, $hook);
    };
}

/// Exports `$hook` as a hook of kind `$kind`, or its slash commands for
/// `Commands`. `#[aw::hook]`, `#[aw::tools]` and `#[aw::commands]` expand
/// to it.
///
/// The `Guest` impl type-checks the hook against its kind in every build;
/// the export glue wit-bindgen generates, which is `unsafe` code, is emitted
/// only when building the component itself: for WebAssembly and not for
/// tests. Natively, and in any crate's test build, there is nothing to
/// export, and `let _ = Export;` keeps the hook's code from reading as
/// unused. `cfg(test)` here is that of the crate the macro expands in.
#[doc(hidden)]
#[macro_export]
macro_rules! __export {
    (Commands, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::commands::exports::aw::hooks::commands::Guest for Export {
                async fn list() -> $crate::Result<::std::vec::Vec<$crate::__private::wit::CommandSpec>> {
                    $crate::commands::export::list::<$hook>().await
                }
                async fn invoke(
                    name: ::std::string::String,
                    args: ::std::string::String,
                ) -> $crate::Result<$crate::__private::wit::Outcome> {
                    $crate::commands::export::invoke::<$hook>(name, args).await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::commands::export_commands!(Export with_types_in $crate::__private::exports::commands);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Driver, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::driver::exports::aw::hooks::driver::Guest for Export {
                async fn run() -> $crate::Result<()> {
                    $crate::driver::export::run::<$hook>().await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::driver::export_driver!(Export with_types_in $crate::__private::exports::driver);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Input, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::input::exports::aw::hooks::input::Guest for Export {
                async fn next() -> $crate::Result<::core::option::Option<$crate::__private::wit::Message>> {
                    $crate::input::export::next::<$hook>().await
                }
                async fn take_waiting() -> $crate::Result<::std::vec::Vec<$crate::__private::wit::Message>> {
                    $crate::input::export::take_waiting::<$hook>().await
                }
                async fn waiting() -> $crate::Result<()> {
                    $crate::input::export::waiting::<$hook>().await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::input::export_input!(Export with_types_in $crate::__private::exports::input);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Context, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::context::exports::aw::hooks::context::Guest for Export {
                async fn prepare(req: $crate::__private::wit::Request) -> $crate::Result<$crate::__private::wit::Request> {
                    $crate::context::export::prepare::<$hook>(req).await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::context::export_context!(Export with_types_in $crate::__private::exports::context);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Model, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::model::exports::aw::hooks::model::Guest for Export {
                async fn complete(
                    req: $crate::__private::wit::Request,
                ) -> $crate::__private::StreamReader<$crate::__private::wit::ModelEvent> {
                    $crate::model::export::complete::<$hook>(req).await
                }
                async fn models() -> $crate::Result<::std::vec::Vec<$crate::__private::wit::ModelInfo>> {
                    $crate::model::export::models::<$hook>().await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::model::export_model!(Export with_types_in $crate::__private::exports::model);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Tools, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::tools::exports::aw::hooks::tools::Guest for Export {
                async fn list() -> $crate::Result<::std::vec::Vec<$crate::__private::wit::ToolSpec>> {
                    $crate::tools::export::list::<$hook>().await
                }
                async fn call(call: $crate::__private::wit::ToolCall) -> $crate::tools::export::Call {
                    $crate::tools::export::call::<$hook>(call)
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::tools::export_tools!(Export with_types_in $crate::__private::exports::tools);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Gate, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::gate::exports::aw::hooks::gate::Guest for Export {
                async fn check(request: $crate::__private::wit::CheckRequest) -> $crate::Result<$crate::__private::wit::Decision> {
                    $crate::gate::export::check::<$hook>(request).await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::gate::export_gate!(Export with_types_in $crate::__private::exports::gate);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Prompt, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::prompt::exports::aw::hooks::prompt::Guest for Export {
                async fn ask(question: $crate::__private::wit::Question) -> $crate::Result<::std::string::String> {
                    $crate::prompt::export::ask::<$hook>(question).await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::prompt::export_prompt!(Export with_types_in $crate::__private::exports::prompt);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
    (Output, $hook:ty) => {
        const _: () = {
            struct Export;
            impl $crate::__private::exports::output::exports::aw::hooks::output::Guest for Export {
                async fn render(
                    events: $crate::__private::StreamReader<$crate::__private::wit::ModelEvent>,
                ) -> $crate::Result<()> {
                    $crate::output::export::render::<$hook>(events).await
                }
                async fn notify(event: $crate::__private::wit::Event) -> $crate::Result<()> {
                    $crate::output::export::notify::<$hook>(event).await
                }
            }
            #[cfg(all(target_family = "wasm", not(test)))]
            $crate::__private::exports::output::export_output!(Export with_types_in $crate::__private::exports::output);
            #[cfg(not(all(target_family = "wasm", not(test))))]
            let _ = Export;
        };
    };
}
