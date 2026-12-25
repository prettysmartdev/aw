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
    /// Two hooks of one tools stack offer a tool of the same name, or one
    /// hook offers a name twice.
    #[error("{}", duplicate_tool(tool, first, second))]
    DuplicateTool {
        /// The tool's name.
        tool: String,
        /// The hook nearer the head of the stack that offers it.
        first: HookRef,
        /// The other hook that offers it; the same hook when it offers
        /// the name twice.
        second: HookRef,
    },
    /// The manifest's `kind` names a kind the component does not export.
    #[error("hook {hook} is a {kind} hook, but its component does not export `{interface}`")]
    MissingExport {
        /// The hook.
        hook: HookRef,
        /// The kind `kind` names.
        kind: aw_data::HookKind,
        /// The interface it must export.
        interface: String,
    },
    /// The component exports no hook interface this host knows.
    #[error("component of hook {hook} exports no aw:hooks@{version} interface, so it is no hook")]
    NoHookExport {
        /// The hook.
        hook: HookRef,
        /// The `aw:hooks` version this host implements.
        version: &'static str,
    },
    /// The manifest is invalid once its hooks' kinds are known: no driver or
    /// two, a driver with a `stack`, or `uses` naming an empty stack.
    #[error(transparent)]
    Manifest(Box<aw_data::ManifestError>),
    /// The component imports an `aw:host` interface aw has removed.
    #[error("component of hook {hook} imports `{import}`, which aw removed: {reason}")]
    RemovedImport {
        /// The hook.
        hook: HookRef,
        /// The import.
        import: String,
        /// Why it was removed.
        reason: &'static str,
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
    /// A directory in the cache could not be read.
    #[error("could not read {}", path.display())]
    Read {
        /// The file or directory.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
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
    /// The session's conversation log is not what aw writes: a corrupt
    /// line, a bad header, or a blob that is missing or changed.
    #[error(transparent)]
    Conversation(aw_data::session::ConversationError),
    /// Another aw process is using the session.
    #[error("another aw is using the session in {}", dir.display())]
    SessionInUse {
        /// The session directory.
        dir: PathBuf,
    },
    /// The session to resume does not exist, or has no record to resume it
    /// from.
    #[error("no session matches {id}")]
    NoSession {
        /// The session's id.
        id: String,
    },
    /// The record of the session to resume cannot be used.
    #[error(transparent)]
    Record(aw_data::session::SessionRecordError),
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
    /// The hooks' settings, as the manifest exposes them, do not fit
    /// together: two claim one flag or command, or the manifest names a
    /// setting no hook declares.
    #[error(transparent)]
    Settings(Box<aw_data::ManifestError>),
    /// The driver returned an error.
    #[error("driver {hook} failed: {message}")]
    DriverFailed {
        /// The driver.
        hook: HookRef,
        /// The error it returned.
        message: String,
    },
    /// A component could not be fetched from its registry.
    #[error(transparent)]
    Fetch(Box<FetchError>),
    /// A reload changes what a running session cannot take on, such as its
    /// driver. The session runs on with the graph it had.
    #[error("the changed manifest cannot apply while aw runs: {}", reasons.join("; "))]
    NeedsRestart {
        /// What changes, one sentence fragment each.
        reasons: Vec<String>,
    },
    /// A hook of a reloaded manifest could not start. The session runs on
    /// with the graph it had.
    #[error("hook {} could not start: it {}", .0.hook, start_reason(&.0.reason))]
    Start(HookFailure),
    /// A default hook's component comes from the registry, but this build of
    /// aw pins no digest for it.
    #[error("default hook {hook} has no digest pinned by this build of aw")]
    UnpinnedDefault {
        /// The hook.
        hook: HookRef,
    },
}

/// Fetching a component from a registry failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.message())]
pub struct FetchError {
    /// The hook the component is for; none when no hook uses it yet, as in
    /// `aw add`.
    pub hook: Option<HookRef>,
    /// The source as written, such as `aw:tools-fs@0.2`.
    pub source_ref: String,
    /// The registry's host.
    pub registry: String,
    /// What went wrong.
    pub failure: FetchFailure,
}

impl FetchError {
    fn message(&self) -> String {
        let FetchError {
            source_ref,
            registry,
            failure,
            ..
        } = self;
        let source = match &self.hook {
            Some(hook) => format!("`{source_ref}` for hook {hook}"),
            None => format!("`{source_ref}`"),
        };
        match failure {
            FetchFailure::Unreachable { .. } => format!("could not reach {registry} to fetch {source}"),
            FetchFailure::Denied { .. } => format!("{registry} refused access to {source}: it is private or not there"),
            FetchFailure::NotFound { pinned: false } => format!("{source} was not found in {registry}"),
            FetchFailure::NotFound { pinned: true } => {
                format!("{registry} no longer has the component {source} is pinned to")
            }
            FetchFailure::Status { status } => format!("{registry} answered HTTP {status} for {source}"),
            FetchFailure::Tampered { .. } => {
                format!("the component {registry} sent for {source} does not match its digest")
            }
            FetchFailure::Oversized { size } => {
                format!("{registry} sent more than the {size} bytes of {source}")
            }
            FetchFailure::NotAComponent { detail } => {
                format!("{source} is not a WebAssembly component artifact: {detail}")
            }
            FetchFailure::TooLarge { size, max } => format!(
                "{registry} says {source} is {} MiB, and aw fetches components of at most {} MiB",
                size.div_ceil(1 << 20),
                max >> 20
            ),
        }
    }
}

/// Why a fetch failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchFailure {
    /// The registry could not be reached, after retries.
    Unreachable {
        /// The network error, for verbose output.
        cause: String,
    },
    /// The registry refused access.
    Denied {
        /// Whether aw sent a credential.
        authenticated: bool,
    },
    /// The registry does not have the component.
    NotFound {
        /// Whether it was asked for by a pinned digest rather than a tag.
        pinned: bool,
    },
    /// The registry answered with an unexpected status, after retries.
    Status {
        /// The HTTP status.
        status: u16,
    },
    /// The bytes do not match the digest they were fetched by.
    Tampered {
        /// The digest asked for.
        expected: Digest,
        /// The digest of the bytes sent.
        actual: Digest,
    },
    /// The registry sent more bytes than the component has.
    Oversized {
        /// The size its manifest gives.
        size: u64,
    },
    /// The artifact is not a single Wasm component.
    NotAComponent {
        /// What it is instead.
        detail: String,
    },
    /// The registry's manifest gives the component a size larger than aw
    /// fetches.
    TooLarge {
        /// The size the manifest gives, in bytes.
        size: u64,
        /// The most aw fetches, in bytes.
        max: u64,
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
    /// The hook passed more to the host in one call than it may.
    TransferLimit {
        /// The most one call passes, in MiB.
        limit_mb: u32,
    },
    /// The hook held more handles at once than it may: resources, streams,
    /// futures and calls in flight.
    HandleLimit {
        /// The most handles one instance holds.
        limit: usize,
    },
    /// The hook trapped.
    Trap {
        /// Wasmtime's description, for verbose output.
        detail: String,
    },
    /// The session's [`InstanceGuard`](crate::InstanceGuard) refused a new
    /// instance of the hook: nothing of it ran.
    Refused {
        /// Why, as the guard says it.
        why: String,
    },
    /// The session's [`InstanceGuard`](crate::InstanceGuard) refused a new
    /// instance of a plugin's hook, because the plugin no longer matches
    /// its pin: nothing of it ran.
    Unpinned {
        /// Why, as the guard says it.
        why: String,
    },
}

/// What is wrong with a tool name that is offered twice.
fn duplicate_tool(tool: &str, first: &HookRef, second: &HookRef) -> String {
    if first.name == second.name {
        format!("hook {first} offers the tool `{tool}` twice")
    } else {
        format!("hooks {first} and {second} both offer a tool named `{tool}`")
    }
}

/// Why a hook could not start, with a trap's detail.
fn start_reason(reason: &FailureReason) -> String {
    match reason {
        FailureReason::Trap { detail } => format!("trapped: {detail}"),
        FailureReason::Refused { why } | FailureReason::Unpinned { why } => why.clone(),
        reason => reason.to_string(),
    }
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
            FailureReason::TransferLimit { limit_mb } => {
                write!(f, "passed more than {limit_mb} MiB to the host in one call")
            }
            FailureReason::HandleLimit { limit } => {
                write!(f, "held more than {limit} handles at once")
            }
            FailureReason::Trap { .. } => f.write_str("trapped"),
            FailureReason::Refused { why } | FailureReason::Unpinned { why } => {
                write!(f, "was not started: {why}")
            }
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
    /// An outgoing HTTP request to a granted host whose name resolves to
    /// an address that is not public; only a grant naming the host
    /// exactly reaches one.
    HttpAddress {
        /// The destination, as `host:port`.
        authority: String,
        /// The address it resolved to.
        address: std::net::IpAddr,
        /// Why the address is not public, as in "a private address".
        reason: &'static str,
    },
    /// An outgoing request with a URL scheme the hook was not granted, such
    /// as plain `http`.
    HttpScheme {
        /// The scheme.
        scheme: String,
        /// The destination, as `host:port`.
        authority: String,
    },
    /// Starting a program the hook was not granted.
    Process {
        /// The program, as the hook named it.
        program: String,
    },
    /// Appending to or replacing the conversation without a
    /// `conversation = "write"` grant.
    ConversationWrite,
    /// Showing `lines` status lines with a grant of `granted` (0 for none).
    Status {
        /// How many lines the hook tried to show.
        lines: usize,
        /// How many it is granted.
        granted: u8,
    },
    /// Reading from or writing to the terminal without a
    /// `terminal = true` grant.
    Terminal,
    /// Starting `program` without a working directory, with no granted
    /// directory to run it in.
    ProcessDirectory {
        /// The program, as the hook named it.
        program: String,
    },
    /// Reading or editing the manifest without a `manifest = true` grant.
    Manifest,
    /// Suggesting the user's next message without a `suggest = true`
    /// grant.
    Suggest,
    /// Using `aw:host/stdio` without a `stdio = true` grant.
    Stdio,
    /// Using `aw:host/stdio`, granted, outside stdio mode (`aw -s`).
    StdioUnavailable,
}

impl fmt::Display for Denial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.capability {
            DeniedCapability::Http { authority } => {
                write!(f, "hook {} was denied network access to {authority}", self.hook)
            }
            DeniedCapability::HttpAddress {
                authority,
                address,
                reason,
            } => write!(
                f,
                "hook {} was denied network access to {authority}: it resolves to {address}, {reason}",
                self.hook
            ),
            DeniedCapability::HttpScheme { scheme, authority } => {
                write!(f, "hook {} was denied {scheme}: requests to {authority}", self.hook)
            }
            DeniedCapability::Process { program } => {
                write!(f, "hook {} was denied starting the program `{program}`", self.hook)
            }
            DeniedCapability::ConversationWrite => {
                write!(f, "hook {} was denied writing the conversation", self.hook)
            }
            DeniedCapability::Status { granted: 0, .. } => {
                write!(f, "hook {} was denied showing status lines", self.hook)
            }
            DeniedCapability::Status { lines, granted } => write!(
                f,
                "hook {} was denied showing {lines} status lines; it is granted {granted}",
                self.hook
            ),
            DeniedCapability::Terminal => {
                write!(f, "hook {} was denied the terminal", self.hook)
            }
            DeniedCapability::Manifest => {
                write!(f, "hook {} was denied the manifest", self.hook)
            }
            DeniedCapability::Suggest => {
                write!(f, "hook {} was denied suggesting the next message", self.hook)
            }
            DeniedCapability::Stdio => {
                write!(f, "hook {} was denied stdin and stdout", self.hook)
            }
            DeniedCapability::StdioUnavailable => write!(
                f,
                "hook {} used stdin and stdout, which are only available in `aw -s`",
                self.hook
            ),
            DeniedCapability::ProcessDirectory { program } => write!(
                f,
                "hook {} started `{program}` without a working directory, and it is granted no directory to run it in",
                self.hook
            ),
        }
    }
}

impl From<aw_data::session::ConversationError> for EngineError {
    fn from(error: aw_data::session::ConversationError) -> Self {
        match error {
            aw_data::session::ConversationError::Io {
                action: aw_data::FileAction::Read,
                path,
                source,
            } => Self::Read { path, source },
            aw_data::session::ConversationError::Io { path, source, .. } => Self::Write { path, source },
            error => Self::Conversation(error),
        }
    }
}

impl From<aw_data::session::SessionRecordError> for EngineError {
    fn from(error: aw_data::session::SessionRecordError) -> Self {
        match error {
            aw_data::session::SessionRecordError::Io { path, source } => Self::Read { path, source },
            error => Self::Record(error),
        }
    }
}

impl From<aw_data::session::StateReadError> for EngineError {
    fn from(error: aw_data::session::StateReadError) -> Self {
        Self::Read {
            path: error.path,
            source: error.source,
        }
    }
}

impl From<aw_data::session::SessionLockError> for EngineError {
    fn from(error: aw_data::session::SessionLockError) -> Self {
        match error {
            aw_data::session::SessionLockError::Held { dir } => Self::SessionInUse { dir },
            aw_data::session::SessionLockError::Io { path, source } => Self::Write { path, source },
        }
    }
}
