//! aw layer 1: the engine.
//!
//! Loads WASI 0.3 components, checks them against their pins and the `aw:hooks`
//! contracts, links hook stacks, sandboxes every hook in its own store and runs
//! a session's driver.
//!
//! ```no_run
//! # async fn run(mut manifest: aw_data::ResolvedManifest, env: aw_data::ProcessEnv) -> Result<(), aw_engine::EngineError> {
//! use aw_engine::{ComponentStore, LockPolicy, Runtime, Session};
//!
//! let runtime = Runtime::new()?;
//! let mut lock = aw_data::Lockfile::default();
//! let store = ComponentStore::new(&runtime, manifest.paths());
//! let prepared = store.prepare(&mut manifest, &mut lock, LockPolicy::Verify, &mut ()).await?;
//! let outcome = Session::builder(&runtime, &manifest, &prepared, &env)
//!     .build()?
//!     .run_with_frontend(&mut ())
//!     .await?;
//! println!("session {}", outcome.id);
//! # Ok(())
//! # }
//! ```

// Generated from the WIT packages; their documentation is the WIT's.
#[allow(missing_docs)]
mod bindings;
mod calls;
mod catalog;
mod commands;
mod component_store;
mod ends;
mod error;
mod events;
mod graph;
pub mod harness;
mod held;
mod host;
mod inspect;
mod limits;
mod live;
mod manifest;
mod net;
mod oci;
mod runtime;
mod sandbox;
mod session;
mod weight;
mod wit;

/// The values of the `aw:hooks` contracts, as hooks send and receive them.
pub use bindings::types as hooks;
pub use catalog::{CatalogEntry, CatalogError, CatalogFuture, EngineCatalog, ListedModel, ModelCatalog};
pub use commands::{BUILTIN_SOURCE, Boundary, Builtin, CommandError, CommandInfo, ReloadTrigger, TurnBoundary};
pub use component_store::{
    ComponentStore, FetchObserver, FetchedComponent, LockPolicy, Prepared, Removed, cached_metadata,
};
pub use ends::{StackEnds, TerminalDefaults};
pub use error::{
    Denial, DeniedCapability, EngineError, FailureReason, FetchError, FetchFailure, HookFailure, HookRef, PinnedBy,
};
pub use graph::Reconfigured;
pub use host::{
    Key, LogRecord, MAX_STDIO_LINE, NamedKey, StatusColor, StatusLine, StatusSpan, StdioError, StreamInfo, Terminal,
    TerminalError, TerminalInfo, TerminalStream,
};
pub use inspect::{ComponentInfo, ExportedHook, InspectError};
pub use live::{HookCall, LiveHook, LiveHooks, RunningTool};
pub use manifest::{AppliesAt, EditSummary, ManifestAnswer, ManifestCall, ManifestRefusal, ManifestRequest};
pub use runtime::Runtime;
pub use sandbox::InstanceGuard;
pub use session::{
    Activity, AskReason, Rejection, Reload, ReloadAnswer, Resumed, Session, SessionBuilder, SessionEvent,
    SessionFrontend, SessionOutcome,
};
