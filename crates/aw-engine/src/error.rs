//! Engine errors and the failures a running session reports.

use std::fmt;
use std::io;
use std::path::PathBuf;

use aw_data::{Digest, Location, ResolvedHook};

/// A hook named in an error, with its manifest entry when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRef {
    /// The hook's name.
    pub name: String,
    /// The hook's manifest entry; none for default hooks.
    pub location: Option<Box<Location>>,
}

impl HookRef {
    pub(crate) fn of(hook: &ResolvedHook) -> Self {
        Self {
            name: hook.name.clone(),
            location: hook.location().cloned().map(Box::new),
        }
    }
}

impl fmt::Display for HookRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}`", self.name)
    }
}

/// What pinned a digest that a component failed to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedBy {
    /// `sha256` in the manifest.
    Manifest,
    /// The lock file.
    Lock,
    /// The aw release, for a default hook.
    Release,
}

/// Preparing or running a session failed.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The WebAssembly engine could not be created.
    #[error("could not start the WebAssembly engine")]
    Runtime(#[source] wasmtime::Error),
    /// A component file does not exist.
    #[error("component {} of hook {hook} does not exist", path.display())]
    ComponentNotFound {
        /// The hook.
        hook: HookRef,
        /// The component file.
        path: PathBuf,
    },
    /// A component file could not be read.
    #[error("could not read component {} of hook {hook}", path.display())]
    ComponentRead {
        /// The hook.
        hook: HookRef,
        /// The component file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// A component's bytes do not match their pinned digest.
    #[error("component of hook {hook} does not match its pinned digest")]
    DigestMismatch {
        /// The hook.
        hook: HookRef,
        /// The pinned digest.
        expected: Digest,
        /// The digest of the bytes on disk.
        actual: Digest,
        /// What pinned it.
        pinned_by: PinnedBy,
    },
    /// The file is a core WebAssembly module or not WebAssembly at all.
    #[error("{} of hook {hook} is not a WebAssembly component", path.display())]
    NotAComponent {
        /// The hook.
        hook: HookRef,
        /// The file.
        path: PathBuf,
    },
    /// The component targets WASI 0.2.
    #[error("component of hook {hook} targets WASI 0.2 (it imports `{import}`); aw runs WASI 0.3 components only")]
    Wasi02 {
        /// The hook.
        hook: HookRef,
        /// The WASI 0.2 import.
        import: String,
    },
    /// The component failed validation or compilation.
    #[error("component of hook {hook} is not valid")]
    InvalidComponent {
        /// The hook.
        hook: HookRef,
        /// Wasmtime's error.
        #[source]
        source: wasmtime::Error,
    },
    /// The component's `aw:metadata` is malformed.
    #[error("component of hook {hook}: {source}")]
    InvalidMetadata {
        /// The hook.
        hook: HookRef,
        /// What is wrong.
        source: aw_data::MetadataError,
    },
    /// The component does not export its kind's interface.
    #[error("hook {hook} is a {kind} hook, but its component does not export `{interface}`")]
    MissingExport {
        /// The hook.
        hook: HookRef,
        /// The hook's kind.
        kind: aw_data::HookKind,
        /// The interface it must export.
        interface: String,
    },
    /// The component imports something aw does not provide.
    #[error("component of hook {hook} imports `{import}`, which aw does not provide")]
    UnsupportedImport {
        /// The hook.
        hook: HookRef,
        /// The import.
        import: String,
    },
    /// Linking the component failed for another reason.
    #[error("could not link hook {hook}")]
    Link {
        /// The hook.
        hook: HookRef,
        /// Wasmtime's error.
        #[source]
        source: wasmtime::Error,
    },
    /// A granted directory could not be opened.
    #[error("could not open {} for hook {hook}", path.display())]
    Preopen {
        /// The hook.
        hook: HookRef,
        /// The granted directory.
        path: PathBuf,
        /// Wasmtime's error.
        #[source]
        source: wasmtime::Error,
    },
    /// A file in the cache or state directories could not be written.
    #[error("could not write {}", path.display())]
    Write {
        /// The file or directory.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// The driver hook trapped or broke a limit, ending the session.
    #[error(transparent)]
    HookFailed(HookFailure),
    /// A hook asked the user something, but input does not come from a
    /// person at a terminal.
    #[error("hook {hook} needs an answer from the user, but aw is not running in a terminal")]
    NeedsTerminal {
        /// The hook that asked.
        hook: HookRef,
    },
    /// The session was started with [`run_with_frontend`](crate::Session::run_with_frontend)
    /// but its manifest has no driver.
    #[error("the session has no driver hook to run")]
    NoDriver,
    /// The driver returned an error.
    #[error("driver {hook} failed: {message}")]
    DriverFailed {
        /// The driver.
        hook: HookRef,
        /// The error it returned.
        message: String,
    },
}

/// A hook trapped or broke a limit. The call fails; the session goes on with a
/// fresh instance of the hook.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("hook {hook} {reason}")]
pub struct HookFailure {
    /// The hook.
    pub hook: HookRef,
    /// What happened.
    pub reason: FailureReason,
}

/// Why a hook call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureReason {
    /// The hook tried to grow its memory past its cap.
    MemoryLimit {
        /// The cap in MiB.
        limit_mb: u32,
    },
    /// The hook computed for longer than its per-call deadline.
    Deadline {
        /// The deadline in milliseconds.
        limit_ms: u64,
    },
    /// The hook trapped.
    Trap {
        /// Wasmtime's description, for verbose output.
        detail: String,
    },
}

impl fmt::Display for FailureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FailureReason::MemoryLimit { limit_mb } => {
                write!(f, "exceeded its memory limit of {limit_mb} MiB")
            }
            FailureReason::Deadline { limit_ms } => {
                write!(f, "exceeded its call deadline of {limit_ms} ms")
            }
            FailureReason::Trap { .. } => f.write_str("trapped"),
        }
    }
}

/// A capability a hook asked for and was not granted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// The hook.
    pub hook: HookRef,
    /// What it asked for.
    pub capability: DeniedCapability,
}

/// The capability in a [`Denial`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeniedCapability {
    /// An outgoing HTTP request to `host:port`.
    Http {
        /// The destination, as `host:port`.
        authority: String,
    },
    /// Starting a program the hook was not granted.
    Process {
        /// The program, as the hook named it.
        program: String,
    },
}

impl fmt::Display for Denial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.capability {
            DeniedCapability::Http { authority } => {
                write!(f, "hook {} was denied network access to {authority}", self.hook)
            }
            DeniedCapability::Process { program } => {
                write!(f, "hook {} was denied starting the program `{program}`", self.hook)
            }
        }
    }
}
