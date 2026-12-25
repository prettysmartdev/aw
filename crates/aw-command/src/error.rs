//! The error taxonomy: every failure a user can see, with its code, exit class,
//! message, location and fix.

use std::io;
use std::path::{Path, PathBuf};

use aw_data::session::{ConversationError, SessionRecordError};
use aw_data::{
    FileAction, HomeError, HookKind, InvalidEndpoint, InvalidProgramStatus, LocateError, Location, LockError,
    ManifestError, MetadataError, ProcessEnv, SettingError,
};
use aw_engine::harness::HarnessError;
use aw_engine::{
    Denial, DeniedCapability, EngineError, FailureReason, FetchError, FetchFailure, HookFailure, InspectError,
    PinnedBy, Rejection,
};

use crate::usage::UsageError;

impl From<EngineError> for AwError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::Manifest(error) => AwError::Manifest(*error),
            EngineError::Settings(error) => AwError::Manifest(*error),
            error => AwError::Engine(error),
        }
    }
}

/// How a failure maps to the process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExitClass {
    /// 1: a runtime failure, such as a component trap.
    Runtime,
    /// 2: invalid usage or configuration.
    Usage,
    /// 3: an integrity failure, such as a digest mismatch.
    Integrity,
    /// 4: something named was not found.
    NotFound,
    /// 130: interrupted by the user.
    Interrupted,
}

impl ExitClass {
    /// The process exit code.
    pub fn code(self) -> u8 {
        match self {
            ExitClass::Runtime => 1,
            ExitClass::Usage => 2,
            ExitClass::Integrity => 3,
            ExitClass::NotFound => 4,
            ExitClass::Interrupted => 130,
        }
    }
}

/// Every error aw shows to a user.
#[derive(Debug, thiserror::Error)]
pub enum AwError {
    /// The manifest could not be read, parsed or resolved.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// The lock file could not be read, parsed or written.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The aw home could not be found.
    #[error(transparent)]
    Home(#[from] HomeError),
    /// No manifest could be selected.
    #[error(transparent)]
    Locate(#[from] LocateError),
    /// Loading or running components failed. A manifest found invalid once
    /// its hooks' kinds were known is [`AwError::Manifest`].
    #[error(transparent)]
    Engine(EngineError),
    /// A component could not be inspected.
    #[error(transparent)]
    Inspect(#[from] InspectError),
    /// A hook could not be tested.
    #[error(transparent)]
    Harness(Box<HarnessError>),
    /// A hook was denied a capability. The session continued.
    #[error("{0}")]
    Denied(Denial),
    /// A file aw reads, writes or removes outside a session could not be.
    #[error("could not {action} {}", path.display())]
    Io {
        /// What aw was doing.
        action: FileAction,
        /// The file or directory.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// `aw init` would overwrite a manifest.
    #[error("{} already exists", path.display())]
    ManifestExists {
        /// The manifest.
        path: PathBuf,
    },
    /// The chosen model provider's API key variable is not set.
    #[error("{provider} reads its API key from {var}, which is not set")]
    MissingKey {
        /// The provider, as its setup preset labels it.
        provider: String,
        /// The environment variable.
        var: String,
    },
    /// The variable that moves a model's endpoint holds no address.
    #[error(transparent)]
    InvalidEndpoint(#[from] InvalidEndpoint),
    /// `AW_PROGRAM_STATUS` holds a value aw does not know.
    #[error(transparent)]
    InvalidProgramStatus(#[from] InvalidProgramStatus),
    /// A model component offers no setup presets to set it up with.
    #[error("{component} declares no model setup presets")]
    NoSetup {
        /// The component, as given.
        component: String,
    },
    /// The manifest already has a hook with the name `aw add` would give.
    #[error("{} already has a hook named `{name}`", manifest.display())]
    HookExists {
        /// The hook name.
        name: String,
        /// The manifest.
        manifest: PathBuf,
    },
    /// A hook name `aw add` would write is not a valid name.
    #[error("`{name}` is not a valid hook name")]
    InvalidHookName {
        /// The name.
        name: String,
    },
    /// A manifest name `aw init` would write is not a valid name.
    #[error("`{name}` is not a valid manifest name")]
    InvalidManifestName {
        /// The name.
        name: String,
    },
    /// The component given on the command line exports no hook interface.
    #[error("{} exports no hook interface", path.display())]
    NoHookExport {
        /// The component.
        path: PathBuf,
    },
    /// The kind picked with `--kind` is not one the component exports.
    #[error("{} does not export the {kind} interface", path.display())]
    KindNotExported {
        /// The component.
        path: PathBuf,
        /// The kind.
        kind: HookKind,
    },
    /// `aw new` would write into a directory that exists.
    #[error("{} already exists", path.display())]
    CrateExists {
        /// The directory.
        path: PathBuf,
    },
    /// `aw test` was pointed at a directory without a `Cargo.toml`.
    #[error("{} is not a hook crate: it has no Cargo.toml", path.display())]
    NotACrate {
        /// The directory.
        path: PathBuf,
    },
    /// The hook crate did not build.
    #[error("{} did not build", path.display())]
    BuildFailed {
        /// The crate's directory.
        path: PathBuf,
    },
    /// `cargo` could not be started.
    #[error("could not run cargo")]
    Cargo {
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The name given to `aw new` is not a valid crate name.
    #[error("`{name}` is not a valid hook crate name")]
    InvalidCrateName {
        /// The name.
        name: String,
    },
    /// `aw new` does not scaffold this kind, or its middleware.
    #[error("aw new cannot create a {kind} {}", if *middleware { "middleware" } else { "hook" })]
    CannotScaffold {
        /// The kind.
        kind: HookKind,
        /// Whether a middleware was asked for.
        middleware: bool,
    },
    /// Test cases failed.
    #[error("{failed} of {total} test cases failed")]
    TestsFailed {
        /// How many failed.
        failed: usize,
        /// How many ran.
        total: usize,
    },
    /// `aw explain` was given a code aw does not have.
    #[error("`{code}` is not an aw error code")]
    UnknownCode {
        /// The code as given.
        code: String,
    },
    /// No manifest exists and there is no terminal to set one up in.
    #[error("no manifest exists yet, and aw cannot ask how to set one up without a terminal")]
    FirstRunNeedsTerminal,
    /// A component source given on the command line is not a reference
    /// aw can fetch.
    #[error("{message}")]
    InvalidSource {
        /// What is wrong with it, naming the source.
        message: String,
    },
    /// `AW_REGISTRY_AUTH` cannot be read.
    #[error("{message}")]
    InvalidRegistryAuth {
        /// What is wrong with it, naming the variable.
        message: String,
    },
    /// A flag's value was refused by the setting it sets.
    #[error(transparent)]
    Setting(#[from] SettingError),
    /// A slash command, or the change it asked for, did not happen. The
    /// session continued.
    #[error(transparent)]
    Rejected(Rejection),
    /// A reload widens what the agent can do, and no one is at the
    /// terminal to approve it. The agent runs on unchanged.
    #[error(
        "the manifest changed in a way that needs your approval, but aw is not chatting with you, so the agent runs as before: {}",
        changes.join("; ")
    )]
    ReloadRefused {
        /// The changes that widen, one line each.
        changes: Vec<String>,
    },
    /// The changed manifest could not be read, loaded or started. The
    /// agent runs on unchanged.
    #[error("the changed manifest was not loaded, so the agent runs as before: {cause}")]
    ReloadFailed {
        /// Why.
        cause: Box<AwError>,
    },
    /// A manifest the user did not choose with `-m` has not been approved,
    /// or changed in a way that widens what the agent can do since it was,
    /// and no one is at a terminal to ask. Nothing of it ran.
    #[error(
        "{}{}you have not approved it as it is now, but aw cannot ask you here",
        path.display(),
        if *chosen { ": " } else { " is not a manifest you chose with -m, and " }
    )]
    ManifestUntrusted {
        /// The manifest.
        path: PathBuf,
        /// Whether the user named it (`aw trust -m <path>`), so only the
        /// approval is missing.
        chosen: bool,
    },
    /// The user answered no when asked whether to trust a manifest they
    /// did not choose with `-m`. Nothing of it ran.
    #[error("{} was not trusted, so nothing of it ran", path.display())]
    ManifestDeclined {
        /// The manifest.
        path: PathBuf,
    },
    /// `--add-dir` was given, and no hook of the manifest takes the
    /// directories: none has an `fs` grant of `{add-dir}`. Nothing ran.
    #[error("no hook of {} takes --add-dir", path.display())]
    AddDirNotTaken {
        /// The manifest.
        path: PathBuf,
    },
    /// `--resume last` found no session: the manifest selected here has none
    /// started in this directory with a message, or there is no manifest.
    #[error("there is no session to resume here: {}", match manifest {
        Some(path) => format!("{} has none with a message that ran in this directory", path.display()),
        None => "no manifest was found".to_string(),
    })]
    NoLastSession {
        /// The manifest selected, if there is one.
        manifest: Option<PathBuf>,
    },
    /// The session to resume was made by an aw that kept no record of it.
    #[error("session {id} cannot be resumed: an aw from before `--resume` made it, and it has no record")]
    UnrecordedSession {
        /// The session's id.
        id: String,
    },
    /// The prefix given to `--resume` is that of several sessions.
    #[error("`{prefix}` matches {} sessions: {}", ids.len(), ids.join(", "))]
    AmbiguousSession {
        /// The prefix as given.
        prefix: String,
        /// The ids it matches, oldest first.
        ids: Vec<String>,
    },
    /// The manifest named on the command line is not the one the session
    /// to resume runs.
    #[error("session {id} runs {}, not {}", recorded.display(), named.display())]
    SessionManifest {
        /// The session's id.
        id: String,
        /// The manifest named on the command line.
        named: PathBuf,
        /// The session's.
        recorded: PathBuf,
    },
    /// A hook asked to edit a manifest entry no hook may edit through
    /// `aw:host/manifest`: its own, or one that holds the `manifest`
    /// grant. Nothing changed.
    #[error(
        "hook `{hook}` may not edit `{target}`: {reason}, and no hook edits an entry that holds the manifest grant"
    )]
    ManifestEditDenied {
        /// The hook that asked.
        hook: String,
        /// The entry it would change.
        target: String,
        /// Why: `it is its own entry`.
        reason: &'static str,
    },
    /// The manifest file is not the one the session runs, or another aw
    /// is editing it. Nothing changed.
    #[error("{} {}, so the edit was not made", path.display(), if *held { "is being edited by another aw" } else { "changed on disk since the session loaded it" })]
    ManifestConflict {
        /// The manifest file.
        path: PathBuf,
        /// Whether another process holds its edit lock.
        held: bool,
    },
    /// `undo` found no edit of this manifest to undo.
    #[error("there is no manifest edit to undo for {}", path.display())]
    NothingToUndo {
        /// The manifest file.
        path: PathBuf,
    },
    /// The manifest file could not be watched for changes. `/reload` still
    /// works.
    #[error("could not watch {} for changes", path.display())]
    WatchFailed {
        /// The manifest file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// The command line is invalid.
    #[error(transparent)]
    Usage(#[from] UsageError),
    /// The terminal could not be read or written while aw asked a
    /// question.
    #[error("could not use the terminal")]
    Terminal(#[source] io::Error),
    /// The working directory could not be read.
    #[error("could not read the current directory")]
    CurrentDir(#[source] io::Error),
    /// The process could not set up what aw needs to run.
    #[error("aw could not start")]
    Startup(#[source] io::Error),
    /// The user interrupted aw.
    #[error("interrupted")]
    Interrupted,
}

impl From<HarnessError> for AwError {
    fn from(error: HarnessError) -> Self {
        AwError::Harness(Box::new(error))
    }
}

/// An error laid out for display: everything a frontend renders, already
/// worded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The stable code, e.g. `AW0213`.
    pub code: &'static str,
    /// One sentence naming what failed.
    pub message: String,
    /// Where in a file, when a file is involved.
    pub location: Option<ReportLocation>,
    /// The fix: a command to run, a line to paste or a value to set.
    pub help: Option<String>,
    /// The underlying causes, outermost first, for verbose output.
    pub causes: Vec<String>,
}

/// A location in a [`Report`], with the path shown as the user knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportLocation {
    /// The path: relative under the working directory, `~/…` under the
    /// home directory.
    pub path: String,
    /// One-based line.
    pub line: usize,
    /// One-based column.
    pub column: usize,
    /// The quoted lines with their numbers.
    pub excerpt: Vec<(usize, String)>,
}

impl AwError {
    /// A file error, for `map_err`.
    pub(crate) fn io(action: FileAction, path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Self {
        let path = path.into();
        move |source| AwError::Io { action, path, source }
    }

    /// The stable error code.
    pub fn code(&self) -> &'static str {
        self.classify().0
    }

    /// The code and the exit class of the error, from one exhaustive match
    /// over every variant, so each maps to exactly one class
    /// (`aspec/uxui/cli.md`). The classes follow the code's hundreds:
    /// `01xx` configuration and `05xx` usage exit 2, `02xx` runtime 1,
    /// `03xx` integrity 3, `04xx` not found 4 and `06xx` interrupts 130.
    fn classify(&self) -> (&'static str, ExitClass) {
        use ExitClass::{Integrity, Interrupted, NotFound, Runtime, Usage};
        match self {
            AwError::Manifest(error) => manifest_code(error),
            AwError::Lock(error) => match error {
                LockError::Io { .. } => ("AW0206", Runtime),
                LockError::Invalid { .. } => ("AW0308", Integrity),
            },
            AwError::Home(HomeError::NoHome) => ("AW0121", Usage),
            AwError::Locate(error) => match error {
                LocateError::NotFound { .. } => ("AW0401", NotFound),
                LocateError::NamedNotFound { .. } => ("AW0402", NotFound),
                LocateError::NoManifest { .. } => ("AW0120", Usage),
            },
            AwError::Engine(error) => engine_code(error),
            AwError::Inspect(error) => inspect_code(error),
            AwError::Harness(error) => match error.as_ref() {
                HarnessError::Inspect(error) => inspect_code(error),
                HarnessError::NoHook { .. } => ("AW0318", Integrity),
                HarnessError::SeveralKinds { .. } => ("AW0503", Usage),
                HarnessError::KindNotExported { .. } => ("AW0131", Usage),
                HarnessError::NoModel { .. } => ("AW0126", Usage),
                HarnessError::Manifest(error) => manifest_code(error),
                HarnessError::Home(HomeError::NoHome) => ("AW0121", Usage),
                HarnessError::Engine(error) => engine_code(error),
                HarnessError::InvalidCase { .. } => ("AW0125", Usage),
                HarnessError::Io {
                    action: FileAction::Read,
                    ..
                } => ("AW0225", Runtime),
                HarnessError::Io { .. } => ("AW0205", Runtime),
            },
            AwError::Denied(denial) => match denial.capability {
                DeniedCapability::Http { .. } => ("AW0213", Runtime),
                DeniedCapability::HttpAddress { .. } => ("AW0270", Runtime),
                DeniedCapability::HttpScheme { .. } => ("AW0271", Runtime),
                DeniedCapability::Process { .. } => ("AW0216", Runtime),
                DeniedCapability::ConversationWrite => ("AW0220", Runtime),
                DeniedCapability::Status { .. } => ("AW0222", Runtime),
                DeniedCapability::Terminal => ("AW0223", Runtime),
                DeniedCapability::ProcessDirectory { .. } => ("AW0224", Runtime),
                DeniedCapability::Manifest => ("AW0233", Runtime),
                DeniedCapability::Suggest => ("AW0237", Runtime),
                DeniedCapability::Stdio => ("AW0240", Runtime),
                DeniedCapability::StdioUnavailable => ("AW0241", Runtime),
            },
            AwError::Io {
                action: FileAction::Read,
                ..
            } => ("AW0225", Runtime),
            AwError::Io { .. } => ("AW0205", Runtime),
            AwError::ManifestExists { .. } => ("AW0122", Usage),
            AwError::MissingKey { .. } => ("AW0123", Usage),
            AwError::InvalidEndpoint(_) => ("AW0130", Usage),
            AwError::InvalidProgramStatus(_) => ("AW0156", Usage),
            AwError::NoSetup { .. } => ("AW0132", Usage),
            AwError::HookExists { .. } => ("AW0124", Usage),
            AwError::InvalidHookName { .. } => ("AW0109", Usage),
            AwError::InvalidManifestName { .. } => ("AW0127", Usage),
            AwError::NoHookExport { .. } => ("AW0318", Integrity),
            AwError::KindNotExported { .. } => ("AW0507", Usage),
            AwError::CrateExists { .. } => ("AW0504", Usage),
            AwError::NotACrate { .. } => ("AW0405", NotFound),
            AwError::BuildFailed { .. } => ("AW0212", Runtime),
            AwError::TestsFailed { .. } => ("AW0214", Runtime),
            AwError::Cargo { .. } => ("AW0215", Runtime),
            AwError::InvalidCrateName { .. } => ("AW0505", Usage),
            AwError::CannotScaffold { .. } => ("AW0506", Usage),
            AwError::UnknownCode { .. } => ("AW0406", NotFound),
            AwError::FirstRunNeedsTerminal => ("AW0502", Usage),
            AwError::InvalidSource { .. } => ("AW0107", Usage),
            AwError::InvalidRegistryAuth { .. } => ("AW0128", Usage),
            AwError::Setting(error) => setting_code(error),
            AwError::Rejected(rejection) => match rejection {
                Rejection::Setting(error) => setting_code(error),
                Rejection::Recreate { .. } => ("AW0227", Runtime),
                Rejection::Command { .. } => ("AW0228", Runtime),
                Rejection::Ambiguous { .. } => ("AW0229", Runtime),
            },
            AwError::ReloadRefused { .. } => ("AW0230", Runtime),
            AwError::ReloadFailed { .. } => ("AW0231", Runtime),
            AwError::WatchFailed { .. } => ("AW0232", Runtime),
            AwError::ManifestEditDenied { .. } => ("AW0234", Runtime),
            AwError::ManifestConflict { .. } => ("AW0235", Runtime),
            AwError::NothingToUndo { .. } => ("AW0236", Runtime),
            AwError::NoLastSession { .. } | AwError::UnrecordedSession { .. } => ("AW0409", NotFound),
            AwError::AmbiguousSession { .. } => ("AW0508", Usage),
            AwError::SessionManifest { .. } => ("AW0509", Usage),
            AwError::ManifestUntrusted { .. } => ("AW0152", Usage),
            AwError::AddDirNotTaken { .. } => ("AW0162", Usage),
            AwError::ManifestDeclined { .. } => ("AW0153", Usage),
            AwError::Usage(_) => ("AW0500", Usage),
            AwError::Terminal(_) => ("AW0226", Runtime),
            AwError::CurrentDir(_) => ("AW0210", Runtime),
            AwError::Startup(_) => ("AW0211", Runtime),
            AwError::Interrupted => ("AW0600", Interrupted),
        }
    }

    /// The exit class.
    pub fn exit_class(&self) -> ExitClass {
        self.classify().1
    }

    /// The fix, as something the user can run, paste or set.
    pub fn help(&self) -> Option<String> {
        let help = match self {
            AwError::Manifest(error) => manifest_help(error),
            AwError::Lock(LockError::Io { path, .. }) => {
                format!("check that {} is writable", dir_of(path))
            }
            AwError::Lock(LockError::Invalid { .. }) => {
                "delete the lock file and run `aw update` to pin the current components".to_string()
            }
            AwError::Home(HomeError::NoHome) => "set AW_HOME to a directory aw can use".to_string(),
            AwError::Locate(error) => locate_help(error),
            AwError::Engine(error) => return engine_help(error),
            AwError::Inspect(error) => inspect_help(error),
            AwError::Harness(error) => return harness_help(error),
            AwError::Denied(denial) => match &denial.capability {
                DeniedCapability::Http { authority } => {
                    format!("grant it in the hook's permissions:\npermissions = {{ http = [\"{authority}\"] }}")
                }
                DeniedCapability::HttpAddress { authority, .. } => format!(
                    "if the hook should reach it, grant that host by name, not through a pattern:\npermissions = {{ http = [\"{authority}\"] }}"
                ),
                DeniedCapability::HttpScheme { scheme, .. } => {
                    format!("grant the scheme in the hook's permissions:\npermissions = {{ schemes = [\"{scheme}\"] }}")
                }
                DeniedCapability::Process { program } => {
                    format!("grant it in the hook's permissions:\npermissions = {{ process = [\"{program}\"] }}")
                }
                DeniedCapability::ConversationWrite => {
                    "grant it in the hook's permissions:\npermissions = { conversation = \"write\" }".to_string()
                }
                DeniedCapability::Status { lines, .. } => format!(
                    "grant it in the hook's permissions, with the most lines it may show:\npermissions = {{ status = {} }}",
                    (*lines).clamp(1, usize::from(aw_data::manifest::MAX_STATUS_LINES))
                ),
                DeniedCapability::Terminal => {
                    "if the hook reads input or shows output, grant it in the hook's permissions:\npermissions = { terminal = true }"
                        .to_string()
                }
                DeniedCapability::ProcessDirectory { .. } => {
                    "grant the hook the directory its programs should run in:\npermissions = { fs = [{ host = \"{cwd}\" }] }"
                        .to_string()
                }
                DeniedCapability::Manifest => {
                    "if the hook should change the agent's manifest, grant it in the hook's permissions:\npermissions = { manifest = true }"
                        .to_string()
                }
                DeniedCapability::Suggest => {
                    "if the hook should suggest your next message, grant it in the hook's permissions:\npermissions = { suggest = true }"
                        .to_string()
                }
                DeniedCapability::Stdio => {
                    "if the hook speaks a protocol over stdin and stdout, grant it in the hook's permissions:\npermissions = { stdio = true }"
                        .to_string()
                }
                DeniedCapability::StdioUnavailable => {
                    "run the agent in stdio mode, where stdin and stdout are the hook's protocol:\naw -s".to_string()
                }
            },
            AwError::Io { action: FileAction::Read, path, .. } => format!("check that {} exists and is readable", path.display()),
            AwError::Io { path, .. } => format!("check that {} exists and is writable", dir_of(path)),
            AwError::ManifestExists { .. } => "edit it, or create another:\naw init --global <name>".to_string(),
            AwError::MissingKey { var, .. } => format!("set it, then run aw again:\nexport {var}=…"),
            AwError::NoSetup { .. } => {
                "give its model hook a preset with aw-sdk's `#[aw::hook(setup(…))]`, or add it with `aw add` and set its config by hand"
                    .to_string()
            }
            AwError::InvalidProgramStatus(_) => format!(
                "turn aw's OSC 7501 reports on or off, or unset it to follow the manifest:\nexport {}=off",
                aw_data::vars::AW_PROGRAM_STATUS
            ),
            AwError::InvalidEndpoint(error) => {
                format!("set it to a host and port or a URL, or unset it:\nexport {}=localhost:11434", error.var)
            }
            AwError::HookExists { .. } => "name the new hook:\naw add <source> --name <name>".to_string(),
            AwError::InvalidHookName { .. } => {
                "name it with lowercase letters, digits, `-` and `_`:\naw add <source> --name my-hook".to_string()
            }
            AwError::InvalidManifestName { .. } => {
                "name it with lowercase letters, digits, `-` and `_`:\naw init --global work".to_string()
            }
            AwError::NoHookExport { .. } => "build it with aw-sdk and #[aw::hook] or #[aw::tools]".to_string(),
            AwError::KindNotExported { path, .. } => {
                format!("see the kinds it exports:\naw inspect {}", path.display())
            }
            AwError::CrateExists { .. } => "pick another name, or move the directory away".to_string(),
            AwError::NotACrate { .. } => {
                "run it in a hook crate, or pass the crate's directory:\naw test <path>".to_string()
            }
            AwError::BuildFailed { .. } => {
                "fix the errors cargo printed above; the target must be installed:\nrustup target add wasm32-wasip3"
                    .to_string()
            }
            AwError::TestsFailed { .. } => {
                "if the new behaviour is right, delete the failing cases' .golden files and run `aw test` again"
                    .to_string()
            }
            AwError::Cargo { .. } => "install Rust with rustup and check that `cargo` is on PATH".to_string(),
            AwError::InvalidCrateName { .. } => {
                "name it with lowercase letters, digits, `-` and `_`, starting with a letter:\naw new --kind gate no-rm"
                    .to_string()
            }
            AwError::CannotScaffold { .. } => "drivers have no middleware: leave out --middleware".to_string(),
            AwError::UnknownCode { .. } => "codes look like AW0213; see docs/08-error-reference.md for every code".to_string(),
            AwError::FirstRunNeedsTerminal => {
                "run `aw init` in a terminal, or pass a manifest with -m <path>".to_string()
            }
            AwError::InvalidSource { .. } => SOURCE_FORMS.to_string(),
            AwError::InvalidRegistryAuth { .. } => {
                "list each registry and its token, separated by commas:\nexport AW_REGISTRY_AUTH=ghcr.io=<token>"
                    .to_string()
            }
            AwError::Setting(error) => setting_help(error, false),
            AwError::Rejected(rejection) => match rejection {
                Rejection::Setting(error) => setting_help(error, true),
                Rejection::Recreate { reason, .. } => match reason {
                    FailureReason::Trap { .. } => {
                        "fix what keeps the hook from starting, such as a granted directory that is gone, then change the setting again; run with -v to see why"
                            .to_string()
                    }
                    FailureReason::Refused { .. } => format!("{REVIEW_FILE}\nthen change the setting again"),
                    FailureReason::Unpinned { .. } => format!("{PIN_AGAIN}\nthen change the setting again"),
                    _ => "raise the hook's limits, or change the setting back:\n/set".to_string(),
                },
                Rejection::Command { hook, .. } => {
                    format!("check the command's arguments with /help, or the session log for what hook `{hook}` said")
                }
                Rejection::Ambiguous { command, hooks } => format!(
                    "type it with the hook's name, or pick one for the bare name in the manifest:\n[aw.aliases]\n{command} = \"{}:{command}\"",
                    hooks.first().map_or("<hook>", String::as_str)
                ),
            },
            AwError::ReloadRefused { .. } => "restart aw to load the changed manifest".to_string(),
            AwError::ReloadFailed { cause } => {
                return cause
                    .help()
                    .or_else(|| Some("fix the manifest and save it again, or type /reload".to_string()));
            }
            AwError::WatchFailed { .. } => "type /reload after you change the manifest".to_string(),
            AwError::ManifestEditDenied { .. } => {
                "edit that entry in the manifest file yourself; aw reloads it and asks before anything widens".to_string()
            }
            AwError::ManifestConflict { held: true, .. } => "wait for the other edit to finish, then try again".to_string(),
            AwError::ManifestConflict { .. } => {
                "wait for the changed file to reload, then make the edit again".to_string()
            }
            AwError::NothingToUndo { .. } => "edit the manifest file to change it back".to_string(),
            AwError::NoLastSession { .. } | AwError::UnrecordedSession { .. } => LIST_SESSIONS.to_string(),
            AwError::AmbiguousSession { ids, .. } => format!(
                "give more of the id of the one you mean:\naw --resume {}",
                ids.last().map_or("<id>", String::as_str)
            ),
            AwError::SessionManifest { id, .. } => {
                format!("leave the manifest out, the session names its own:\naw --resume {id}")
            }
            AwError::AddDirNotTaken { .. } => {
                "let a hook use the directories you name, for example the file tools:\npermissions = { fs = [{ host = \"{cwd}\", mode = \"rw\" }, { host = \"{add-dir}\", mode = \"rw\" }] }"
                    .to_string()
            }
            AwError::ManifestUntrusted { chosen: true, .. } => {
                "run `aw trust` in a terminal to read and approve it, or approve it unread with `aw trust --yes`"
                    .to_string()
            }
            AwError::ManifestUntrusted { .. } => {
                "run `aw trust` in a terminal in that directory to read and approve it (`aw trust --yes` approves it unread), or name it yourself with -m <path>"
                    .to_string()
            }
            AwError::ManifestDeclined { .. } => {
                "read it with `aw check` and approve it with `aw trust`, or run another manifest with -m <path> or `aw run <name>`".to_string()
            }
            AwError::Usage(error) => error.help(),
            AwError::Terminal(_) => {
                "run aw in a terminal it can read keys from, or give the manifest to use with -m <path>".to_string()
            }
            AwError::CurrentDir(_) => "run aw from a directory that exists and you can read".to_string(),
            AwError::Startup(_) => "run with -v to see why; check the process's resource limits".to_string(),
            AwError::Interrupted => return None,
        };
        Some(help)
    }

    /// The manifest, lock or test case location the error points at.
    pub fn location(&self) -> Option<&Location> {
        match self {
            AwError::Harness(error) => match error.as_ref() {
                HarnessError::Manifest(error) => error.location(),
                HarnessError::InvalidCase { location, .. } => Some(location),
                HarnessError::Engine(error) => engine_location(error),
                _ => None,
            },
            AwError::Manifest(error) => error.location(),
            AwError::Lock(LockError::Invalid { location, .. }) => Some(location),
            AwError::Engine(error) => engine_location(error),
            AwError::Denied(denial) => denial.hook.location.as_deref(),
            AwError::ReloadFailed { cause } => cause.location(),
            _ => None,
        }
    }

    /// Lays the error out for display, with paths as the user knows them.
    pub fn report(&self, env: &ProcessEnv) -> Report {
        let mut causes = Vec::new();
        let mut source = std::error::Error::source(self);
        while let Some(cause) = source {
            causes.push(cause.to_string());
            source = cause.source();
        }
        match self {
            AwError::Engine(EngineError::HookFailed(HookFailure {
                reason: FailureReason::Trap { detail },
                ..
            })) => causes.push(detail.clone()),
            AwError::Engine(EngineError::Fetch(error)) => {
                if let FetchFailure::Unreachable { cause } = &error.failure {
                    causes.push(cause.clone());
                }
            }
            _ => {}
        }
        Report {
            code: self.code(),
            message: self.to_string(),
            location: self.location().map(|location| ReportLocation {
                path: display_path(&location.path, env),
                line: location.line,
                column: location.column,
                excerpt: location.excerpt.clone(),
            }),
            help: self.help(),
            causes,
        }
    }
}

/// `path` as the user knows it: relative under the working directory, `~/…`
/// under the home directory, else absolute.
pub(crate) fn display_path(path: &Path, env: &ProcessEnv) -> String {
    // A path whose links were resolved (a grant's directory) is still under
    // the working directory when that is itself reached through a link.
    let real = env.cwd().canonicalize().ok();
    let under_cwd = path
        .strip_prefix(env.cwd())
        .ok()
        .or_else(|| path.strip_prefix(real.as_deref()?).ok());
    if let Some(relative) = under_cwd {
        if relative.as_os_str().is_empty() {
            return ".".to_string();
        }
        return relative.display().to_string();
    }
    match env.home_dir().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn dir_of(path: &Path) -> String {
    path.parent().unwrap_or(path).display().to_string()
}

/// A manifest problem aw continued after, as a warning line: the message,
/// its code and its fix.
pub(crate) fn warning_text(error: &ManifestError) -> String {
    let (code, _) = manifest_code(error);
    format!("{error} ({code}): {}", manifest_help(error))
}

/// The code of a config problem: AW0146 for a top-level key, AW0147 and
/// AW0148 for a nested one, AW0149 and AW0150 for a reference at any depth.
fn config_code(path: &aw_data::ConfigPath, problem: &aw_data::ConfigProblem) -> &'static str {
    use aw_data::ConfigProblem;
    match problem {
        ConfigProblem::MalformedSecret { .. } => "AW0149",
        ConfigProblem::SecretNotAllowed { .. } => "AW0150",
        _ if path.depth() == 1 => "AW0146",
        ConfigProblem::Unknown { .. } => "AW0147",
        ConfigProblem::Type { .. } | ConfigProblem::NotOneOf { .. } | ConfigProblem::Missing { .. } => "AW0148",
    }
}

fn manifest_code(error: &ManifestError) -> (&'static str, ExitClass) {
    use ExitClass::{Integrity, NotFound, Usage};
    match error {
        ManifestError::Read { .. } => ("AW0100", Usage),
        ManifestError::Syntax { .. } => ("AW0101", Usage),
        ManifestError::Invalid { .. } => ("AW0102", Usage),
        ManifestError::UnsupportedVersion { .. } => ("AW0103", Usage),
        ManifestError::NeedsNewerAw { .. } => ("AW0117", Usage),
        ManifestError::NameTaken { .. } => ("AW0118", Usage),
        ManifestError::NotBelow { .. } => ("AW0119", Usage),
        ManifestError::ReservedName { .. } => ("AW0129", Usage),
        ManifestError::DuplicateName { .. } => ("AW0104", Usage),
        ManifestError::UnknownKind { .. } => ("AW0105", Usage),
        ManifestError::MissingSource { .. } => ("AW0106", Usage),
        ManifestError::InvalidSource { .. } => ("AW0107", Usage),
        ManifestError::UnknownStack { .. } => ("AW0108", Usage),
        ManifestError::InvalidName { .. } => ("AW0109", Usage),
        ManifestError::InvalidGrant { .. } => ("AW0110", Usage),
        ManifestError::InvalidLimit { .. } => ("AW0111", Usage),
        ManifestError::NoDriver { .. } => ("AW0112", Usage),
        ManifestError::MultipleDrivers { .. } => ("AW0113", Usage),
        ManifestError::MissingSecret { .. } => ("AW0114", Usage),
        ManifestError::InvalidDigest { .. } => ("AW0115", Usage),
        ManifestError::DriverStack { .. } => ("AW0116", Usage),
        ManifestError::GrantPathMissing { .. } => ("AW0404", NotFound),
        ManifestError::AddedDirMissing { .. } => ("AW0404", NotFound),
        ManifestError::AddedDirPath { .. } => ("AW0143", Usage),
        ManifestError::UnknownSetting { .. } => ("AW0133", Usage),
        ManifestError::SettingCollision { .. } => ("AW0134", Usage),
        ManifestError::InvalidAlias { .. } => ("AW0135", Usage),
        ManifestError::ShadowsBuiltin { .. } => ("AW0136", Usage),
        ManifestError::SettingWidened { .. } => ("AW0137", Usage),
        ManifestError::NotInFile { .. } => ("AW0142", Usage),
        ManifestError::GrantGuestPath { .. } => ("AW0143", Usage),
        ManifestError::DuplicateGuestPath { .. } => ("AW0144", Usage),
        ManifestError::InvalidTerminal { .. } => ("AW0145", Usage),
        ManifestError::InvalidConfig { path, problem, .. } => (config_code(path, problem), Usage),
        ManifestError::InvalidSecretFormat { .. } => ("AW0151", Usage),
        ManifestError::UnknownPlaceholder { .. } => ("AW0160", Usage),
        ManifestError::InvalidHttpPattern { .. } => ("AW0180", Usage),
        ManifestError::InvalidScheme { .. } => ("AW0181", Usage),
        ManifestError::NoHomeForGrant { .. } => ("AW0161", Usage),
        ManifestError::PluginProgramOutside { .. } => ("AW0170", Usage),
        ManifestError::PluginSource { .. } => ("AW0171", Usage),
        ManifestError::UnknownPluginHook { .. } => ("AW0172", Usage),
        ManifestError::PluginMcpInvalid { .. } => ("AW0321", Integrity),
        ManifestError::PluginHookInvalid { .. } => ("AW0322", Integrity),
        ManifestError::InvalidPlugin { .. } => ("AW0323", Integrity),
        ManifestError::PluginIgnored { .. } => ("AW0324", Integrity),
        ManifestError::PluginChanged { .. } => ("AW0325", Integrity),
        ManifestError::PluginMissing { .. } => ("AW0408", NotFound),
    }
}

/// The codes of a refused flag or `/set` value. They are usage errors
/// whether a flag or a command gave the value.
fn setting_code(error: &SettingError) -> (&'static str, ExitClass) {
    match error {
        SettingError::InvalidValue { .. } => ("AW0138", ExitClass::Usage),
        SettingError::Reference { .. } => ("AW0139", ExitClass::Usage),
        SettingError::Unknown { .. } => ("AW0140", ExitClass::Usage),
        SettingError::Locked { .. } => ("AW0141", ExitClass::Usage),
    }
}

/// The fix for a refused value, given with `/set` when `chatting`, else
/// with a flag.
fn setting_help(error: &SettingError, chatting: bool) -> String {
    match error {
        SettingError::InvalidValue { setting, .. } if chatting => {
            format!("give a value it takes, or pick one:\n/set {setting}")
        }
        SettingError::InvalidValue { .. } => {
            "give a value it takes; `aw --help` lists each flag's values".to_string()
        }
        SettingError::Reference { .. } => {
            "flags and /set take literal values; put a secret in the hook's config in the manifest:\nconfig = { api_key = { env = \"NAME\" } }"
                .to_string()
        }
        SettingError::Unknown { known, .. } if known.is_empty() => {
            "no setting can change now; see each hook's settings with aw inspect <component>".to_string()
        }
        SettingError::Unknown { known, .. } => format!("use one of: {}", known.join(", ")),
        SettingError::Locked { setting, .. } => {
            let (hook, _) = setting.split_once('.').unwrap_or((setting, ""));
            format!("set it before the session starts, in hook `{hook}`'s config or with its flag")
        }
    }
}

fn engine_code(error: &EngineError) -> (&'static str, ExitClass) {
    use ExitClass::{Integrity, NotFound, Runtime, Usage};
    match error {
        EngineError::Runtime(_) => ("AW0200", Runtime),
        EngineError::ComponentNotFound { .. } => ("AW0403", NotFound),
        EngineError::ComponentRead { .. } => ("AW0207", Runtime),
        EngineError::DigestMismatch {
            pinned_by: PinnedBy::Lock,
            ..
        } => ("AW0301", Integrity),
        EngineError::DigestMismatch { .. } => ("AW0302", Integrity),
        EngineError::NotAComponent { .. } => ("AW0303", Integrity),
        EngineError::Wasi02 { .. } => ("AW0304", Integrity),
        EngineError::MissingExport { .. } => ("AW0305", Integrity),
        EngineError::NoHookExport { .. } => ("AW0310", Integrity),
        EngineError::Manifest(error) | EngineError::Settings(error) => manifest_code(error),
        EngineError::RemovedImport { .. } => ("AW0326", Integrity),
        EngineError::UnsupportedImport { .. } => ("AW0306", Integrity),
        EngineError::InvalidComponent { .. } => ("AW0307", Integrity),
        EngineError::InvalidMetadata { source, .. } if source.needs_newer_aw() => ("AW0316", Integrity),
        EngineError::InvalidMetadata {
            source: MetadataError::InvalidSetting { .. } | MetadataError::InvalidConfigKey { .. },
            ..
        } => ("AW0320", Integrity),
        EngineError::InvalidMetadata { .. } => ("AW0309", Integrity),
        EngineError::Link { .. } => ("AW0208", Runtime),
        EngineError::Preopen { .. } => ("AW0209", Runtime),
        EngineError::Read { .. } => ("AW0225", Runtime),
        EngineError::Write { .. } => ("AW0205", Runtime),
        EngineError::SessionInUse { .. } => ("AW0221", Runtime),
        EngineError::NoSession { .. } => ("AW0409", NotFound),
        EngineError::Record(_) => ("AW0155", Usage),
        EngineError::Conversation(error) => match error {
            ConversationError::Io { .. } => ("AW0205", Runtime),
            ConversationError::MissingHeader { .. }
            | ConversationError::UnknownVersion { .. }
            | ConversationError::CorruptLine { .. } => ("AW0314", Integrity),
            ConversationError::MissingBlob { .. } | ConversationError::BlobMismatch { .. } => ("AW0315", Integrity),
        },
        EngineError::HookFailed(failure) => match failure.reason {
            FailureReason::Trap { .. } => ("AW0201", Runtime),
            FailureReason::MemoryLimit { .. } => ("AW0202", Runtime),
            FailureReason::Deadline { .. } => ("AW0203", Runtime),
            FailureReason::TransferLimit { .. } => ("AW0242", Runtime),
            FailureReason::HandleLimit { .. } => ("AW0243", Runtime),
            FailureReason::Refused { .. } => ("AW0238", Runtime),
            FailureReason::Unpinned { .. } => ("AW0231", Runtime),
        },
        EngineError::DuplicateTool { .. } => ("AW0154", Usage),
        EngineError::NoDriver => ("AW0112", Usage),
        EngineError::DriverFailed { .. } => ("AW0204", Runtime),
        EngineError::NeedsTerminal { .. } => ("AW0501", Usage),
        EngineError::Fetch(error) => match error.failure {
            FetchFailure::Unreachable { .. } => ("AW0217", Runtime),
            FetchFailure::Denied { .. } => ("AW0218", Runtime),
            FetchFailure::Status { .. } => ("AW0219", Runtime),
            FetchFailure::NotFound { .. } => ("AW0407", NotFound),
            FetchFailure::Tampered { .. } => ("AW0311", Integrity),
            FetchFailure::Oversized { .. } => ("AW0319", Integrity),
            FetchFailure::NotAComponent { .. } => ("AW0312", Integrity),
            FetchFailure::TooLarge { .. } => ("AW0317", Integrity),
        },
        EngineError::UnpinnedDefault { .. } => ("AW0313", Integrity),
        EngineError::NeedsRestart { .. } | EngineError::Start(_) => ("AW0231", Runtime),
    }
}

fn inspect_code(error: &InspectError) -> (&'static str, ExitClass) {
    use ExitClass::{Integrity, NotFound, Runtime};
    match error {
        InspectError::NotFound { .. } => ("AW0403", NotFound),
        InspectError::Read { .. } => ("AW0207", Runtime),
        InspectError::NotAComponent { .. } => ("AW0303", Integrity),
        InspectError::Wasi02 { .. } => ("AW0304", Integrity),
        InspectError::Invalid { .. } => ("AW0307", Integrity),
        InspectError::Metadata { source, .. } if source.needs_newer_aw() => ("AW0316", Integrity),
        InspectError::Metadata {
            source: MetadataError::InvalidSetting { .. } | MetadataError::InvalidConfigKey { .. },
            ..
        } => ("AW0320", Integrity),
        InspectError::Metadata { .. } => ("AW0309", Integrity),
    }
}

/// The fix for a component that needs a newer aw.
const NEWER_AW: &str = "update aw, or use a version of the component built for this aw";

/// The fix for a file that is no component aw can run.
const BUILD_WASI_03: &str = "build it as a WASI 0.3 component for the wasm32-wasip3 target";

fn inspect_help(error: &InspectError) -> String {
    match error {
        InspectError::NotFound { .. } => "check the path, or build the component first".to_string(),
        InspectError::Read { path, .. } => format!("check that {} is readable", path.display()),
        InspectError::NotAComponent { .. } | InspectError::Wasi02 { .. } => BUILD_WASI_03.to_string(),
        InspectError::Invalid { .. } => "rebuild the component: the file may be truncated or corrupt".to_string(),
        InspectError::Metadata { source, .. } if source.needs_newer_aw() => NEWER_AW.to_string(),
        InspectError::Metadata { .. } => {
            "rebuild the component with aw-sdk, which writes its aw:metadata section".to_string()
        }
    }
}

fn harness_help(error: &HarnessError) -> Option<String> {
    let help = match error {
        HarnessError::Inspect(error) => inspect_help(error),
        HarnessError::NoHook { .. } => "build it with aw-sdk and #[aw::hook] or #[aw::tools]".to_string(),
        HarnessError::SeveralKinds { kinds, .. } => {
            let kind = kinds.first().map_or("model", |kind| kind.as_str());
            format!(
                "a case without [[call]] makes one kind's default call; pick the kind in the test case:\nkind = \"{kind}\""
            )
        }
        HarnessError::KindNotExported { .. } => "fix `kind` in the test case".to_string(),
        HarnessError::NoModel { .. } => {
            "select a manifest with a model hook to record with:\naw test --record -m <path>".to_string()
        }
        HarnessError::Manifest(error) => manifest_help(error),
        HarnessError::Home(HomeError::NoHome) => "set AW_HOME to a directory aw can use".to_string(),
        HarnessError::Engine(error) => return engine_help(error),
        HarnessError::InvalidCase { .. } => "see the test case format in docs/05-writing-hooks.md".to_string(),
        HarnessError::Io {
            action: FileAction::Read,
            path,
            ..
        } => format!("check that {} exists and is readable", path.display()),
        HarnessError::Io { path, .. } => format!("check that {} exists and is writable", dir_of(path)),
    };
    Some(help)
}

/// The ways to name a hook's component.
const SOURCE_FORMS: &str = "name a published component, an OCI artifact or a local file:\nsource = \"aw:tools-fs@0.2\"\nsource = \"oci://ghcr.io/<owner>/<repository>:<tag>\"\npath = \"hook.wasm\"";

fn manifest_help(error: &ManifestError) -> String {
    match error {
        ManifestError::InvalidConfig { path, problem, .. } => problem.fix(path),
        ManifestError::InvalidSecretFormat { .. } => aw_data::SecretFormat::FIX.to_string(),
        ManifestError::NotInFile { hook, below: true, .. } => format!(
            "add an entry that replaces it, with `replace = true`, or remove it with remove-hook:\n[[hook]]\nname = \"{hook}\"\nreplace = true"
        ),
        ManifestError::NotInFile { known, .. } if known.is_empty() => {
            "the manifest file has no hooks yet; add one with add-hook".to_string()
        }
        ManifestError::NotInFile { known, .. } => format!("name one of the file's hooks: {}", known.join(", ")),
        ManifestError::Read { path, .. } => format!("check that {} is a readable file", path.display()),
        ManifestError::Syntax { .. } => "fix the TOML syntax at the marked position".to_string(),
        ManifestError::Invalid { .. } => "see docs/03-manifests.md for the fields a manifest accepts".to_string(),
        ManifestError::UnsupportedVersion { .. } => {
            "a newer aw wrote it: update aw, or set `manifest = 1` in the [aw] table".to_string()
        }
        ManifestError::NeedsNewerAw { .. } => {
            "update aw to a version the manifest allows, or change `requires` in the [aw] table".to_string()
        }
        ManifestError::NameTaken { name, .. } => format!(
            "to replace the hook below, say so in this entry:\nreplace = true\nto keep both, rename this one; to drop the one below, list it in [aw] remove = [\"{name}\"]"
        ),
        ManifestError::NotBelow { field, known, .. } => {
            let names = if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            };
            match *field {
                "replace" => format!(
                    "remove `replace = true` to add the hook, or name one of the hooks below: {names}"
                ),
                _ => format!("name one of the hooks below: {names}"),
            }
        }
        ManifestError::ReservedName { name, .. } => {
            let suggestion = name.replace(aw_data::manifest::NAMESPACE_SEPARATOR, "-");
            format!(
                "name it without `:`, such as `{suggestion}`; to replace a plugin's hook, add `replace = true`"
            )
        }
        ManifestError::InvalidTerminal { .. } => format!(
            "[aw.terminal] takes:\nosc = \"auto\"  # or \"on\" or \"off\"\ntitle = \"aw · {{state}}\"  # placeholders: {}\nprogram_status = \"on\"  # or \"off\"",
            aw_data::manifest::TITLE_PLACEHOLDERS
                .iter()
                .map(|name| format!("{{{name}}}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ManifestError::DuplicateName { .. } => "give each [[hook]] a unique `name`".to_string(),
        ManifestError::UnknownKind { .. } => format!("use one of: {}", HookKind::NAMES.join(", ")),
        ManifestError::MissingSource { .. } => SOURCE_FORMS.to_string(),
        ManifestError::InvalidSource { .. } => SOURCE_FORMS.to_string(),
        ManifestError::UnknownStack { kind, stack, .. } => {
            format!("add a {kind} hook with `stack = \"{stack}\"`, or remove `{kind}` from `uses`")
        }
        ManifestError::InvalidName { .. } => "rename it, for example `my-hook`".to_string(),
        ManifestError::InvalidGrant { .. } => "grants look like:\npermissions = { fs = [{ host = \"{cwd}\", mode = \"ro\" }], http = [\"api.example.com:443\"], env = [\"NAME\"] }\nan fs grant may add `guest = \"/path\"`, an absolute path the hook sees the directory at; `{ host = \"{add-dir}\", mode = \"rw\" }`, alone and once, is every directory given with --add-dir".to_string(),
        ManifestError::InvalidLimit { .. } => {
            "use `memory_mb` from 1 to 4096 and `call_timeout_ms` from 1 to 3600000".to_string()
        }
        ManifestError::NoDriver { .. } => "add a hook that runs the agent loop:\nkind = \"driver\"".to_string(),
        ManifestError::MultipleDrivers { second, .. } => {
            format!("remove `{second}`, or narrow its `kind` to kinds other than `driver`")
        }
        ManifestError::MissingSecret { var, .. } => format!("set it before running aw:\nexport {var}=…"),
        ManifestError::InvalidDigest { .. } => {
            "use the component's SHA-256 as 64 lowercase hex digits, as `sha256sum` prints it".to_string()
        }
        ManifestError::DriverStack { .. } => {
            "a session has one driver and no driver stacks: remove `driver` from `uses`, or `stack` from the driver"
                .to_string()
        }
        ManifestError::GrantPathMissing { .. } => "create the directory, or fix `host` in the grant".to_string(),
        ManifestError::AddedDirMissing { .. } => {
            "create the directory, or fix the path given with --add-dir; a relative one starts in the current directory"
                .to_string()
        }
        ManifestError::AddedDirPath { .. } => {
            "grant the directory in the manifest instead, with the absolute path the hook should see it at:\nfs = [{ host = \"/path/to/dir\", guest = \"/work\" }]".to_string()
        }
        ManifestError::UnknownPlaceholder { .. } => {
            "use `{cwd}` for the directory aw runs in, `{home}` for your home directory or `{add-dir}`, alone, for the directories given with --add-dir, or write the path out:\nfs = [{ host = \"{home}/.agents/skills\", mode = \"ro\" }]".to_string()
        }
        ManifestError::NoHomeForGrant { .. } => {
            "write the directory out in full instead of `{home}`, or set HOME".to_string()
        }
        ManifestError::InvalidHttpPattern { .. } => {
            "use `*` only as the whole leftmost label or the whole host, with a port:\nhttp = [\"api.example.com:443\", \"*.example.com:443\", \"*:443\"]".to_string()
        }
        ManifestError::InvalidScheme { .. } => {
            "write the scheme in lowercase without `:`:\nschemes = [\"http\"]".to_string()
        }
        ManifestError::PluginProgramOutside { .. } => {
            "grant a program inside the plugin, such as `./bin/server`, or a program name or absolute path".to_string()
        }
        ManifestError::PluginSource { .. } => {
            "give the plugin's directory, or the name of one in your aw config's plugins directory:\npath = \"./plugins/devtools\"\nname = \"devtools\"".to_string()
        }
        ManifestError::UnknownPluginHook { ships, .. } if ships.is_empty() => {
            "the plugin ships no aw hooks: remove `hooks.<name>`".to_string()
        }
        ManifestError::UnknownPluginHook { ships, .. } => format!("name one of the hooks it ships: {}", ships.join(", ")),
        ManifestError::PluginMcpInvalid { .. } => {
            "fix the plugin's mcp.json, or leave its MCP servers out with `mcp = false`; its other parts still load"
                .to_string()
        }
        ManifestError::PluginHookInvalid { .. } => {
            "fix the hook's entry under `extensions.\"dev.prettysmart.aw\".hooks` in plugin.json; the plugin's other parts still load".to_string()
        }
        ManifestError::InvalidPlugin { .. } => {
            "fix plugin.json to match Agent Plugins 1.0.0, or remove the `[[plugin]]` entry".to_string()
        }
        ManifestError::PluginIgnored { .. } => "nothing to do: aw loads the plugin's other parts".to_string(),
        ManifestError::PluginChanged { .. } => PIN_AGAIN.to_string(),
        ManifestError::PluginMissing { .. } => {
            "create the directory, or fix `path` or `name` in the `[[plugin]]` entry".to_string()
        }
        ManifestError::UnknownSetting { declared, .. } if declared.is_empty() => {
            "its component declares no settings: remove the `settings` entry".to_string()
        }
        ManifestError::UnknownSetting { declared, .. } => format!("use one of: {}", declared.join(", ")),
        ManifestError::SettingWidened { .. } => {
            "the manifest can hide, rename or lock a setting, never allow more than its component declares: remove the entry"
                .to_string()
        }
        ManifestError::SettingCollision { kind, name, target, .. } => format!(
            "pick the one the {kind} reaches:\n[aw.aliases]\n{name} = \"{target}\"\nor rename the other in its hook's entry:\nsettings.<key> = {{ {kind} = \"<new-name>\" }}"
        ),
        ManifestError::ShadowsBuiltin { kind, .. } => format!(
            "rename it in its hook's entry, or hide it:\nsettings.<key> = {{ {kind} = \"<new-name>\" }}"
        ),
        ManifestError::InvalidAlias { .. } => {
            "alias a setting as `<hook>.<key>` or a command as `<hook>:<command>`:\n[aw.aliases]\nmodel = \"router.model\"".to_string()
        }
        ManifestError::GrantGuestPath { .. } => {
            "give the grant the absolute path the hook should see the directory at:\nfs = [{ host = \"{cwd}\", guest = \"/work\" }]".to_string()
        }
        ManifestError::DuplicateGuestPath { .. } => {
            "remove one of the grants, or give one a different `guest` path".to_string()
        }
    }
}

fn locate_help(error: &LocateError) -> String {
    match error {
        LocateError::NotFound { .. } => "check the path given with -m/--manifest or AW_MANIFEST".to_string(),
        LocateError::NamedNotFound {
            name, dir, available, ..
        } => {
            if available.is_empty() {
                format!("create {}", dir.join(format!("{name}.toml")).display())
            } else {
                format!("use one of: {}", available.join(", "))
            }
        }
        LocateError::NoManifest { .. } => "create aw.toml in this directory, or pass one with -m <path>".to_string(),
    }
}

/// The fix when there is no session to resume.
const LIST_SESSIONS: &str = "list the sessions that can be resumed:\naw ls --sessions";

/// The fix for a hook that was not started because a file its config
/// names is not as the user approved it (`security.md` rule 26).
const REVIEW_FILE: &str = "read the file, then approve it as it is now (or put it back as it was):\n/reload";

/// The fix for a plugin whose files are not those it was pinned with.
const PIN_AGAIN: &str = "if you changed the plugin, or trust the change, pin it again with `aw update`";

fn engine_hook(error: &EngineError) -> Option<&aw_engine::HookRef> {
    match error {
        EngineError::ComponentNotFound { hook, .. }
        | EngineError::ComponentRead { hook, .. }
        | EngineError::DigestMismatch { hook, .. }
        | EngineError::NotAComponent { hook, .. }
        | EngineError::Wasi02 { hook, .. }
        | EngineError::InvalidComponent { hook, .. }
        | EngineError::MissingExport { hook, .. }
        | EngineError::NoHookExport { hook, .. }
        | EngineError::RemovedImport { hook, .. }
        | EngineError::UnsupportedImport { hook, .. }
        | EngineError::Link { hook, .. }
        | EngineError::Preopen { hook, .. }
        | EngineError::DriverFailed { hook, .. }
        | EngineError::InvalidMetadata { hook, .. }
        | EngineError::NeedsTerminal { hook }
        | EngineError::UnpinnedDefault { hook } => Some(hook),
        EngineError::HookFailed(failure) | EngineError::Start(failure) => Some(&failure.hook),
        EngineError::DuplicateTool { second, .. } => Some(second),
        EngineError::Fetch(error) => error.hook.as_ref(),
        EngineError::Runtime(_)
        | EngineError::Read { .. }
        | EngineError::Write { .. }
        | EngineError::NoDriver
        | EngineError::NeedsRestart { .. }
        | EngineError::SessionInUse { .. }
        | EngineError::NoSession { .. }
        | EngineError::Record(_)
        | EngineError::Conversation(_)
        | EngineError::Manifest(_)
        | EngineError::Settings(_) => None,
    }
}

/// Where in the manifest an engine error is: its hook's entry, or the
/// manifest error's own location.
fn engine_location(error: &EngineError) -> Option<&Location> {
    match error {
        EngineError::Manifest(error) | EngineError::Settings(error) => error.location(),
        error => engine_hook(error).and_then(|hook| hook.location.as_deref()),
    }
}

fn engine_help(error: &EngineError) -> Option<String> {
    let help = match error {
        EngineError::Runtime(_) => {
            "aw could not set up WebAssembly on this machine; run with -v to see why, and report it at https://github.com/prettysmartdev/aw/issues"
                .to_string()
        }
        EngineError::ComponentNotFound { hook, .. } if hook.location.is_none() => {
            "it is one of aw's default hooks: build them with `make guest`, or set `defaults = false` under [aw]"
                .to_string()
        }
        EngineError::ComponentNotFound { .. } => "build the component, or fix `path` in the manifest".to_string(),
        EngineError::ComponentRead { path, .. } => format!("check that {} is readable", path.display()),
        EngineError::DigestMismatch {
            pinned_by: PinnedBy::Lock,
            ..
        } => "if the component changed on purpose, pin the new digest:\naw update".to_string(),
        EngineError::DigestMismatch {
            pinned_by: PinnedBy::Manifest,
            actual,
            ..
        } => format!(
            "if the component changed on purpose, update the manifest, then pin the new digest with `aw update`:\nsha256 = \"{actual}\""
        ),
        EngineError::DigestMismatch {
            pinned_by: PinnedBy::Release,
            ..
        } => "reinstall aw: its default components must not be modified".to_string(),
        EngineError::NotAComponent { .. } | EngineError::Wasi02 { .. } => BUILD_WASI_03.to_string(),
        EngineError::MissingExport { .. } => {
            "narrow `kind` to kinds the component exports, as `aw inspect` lists them, or leave `kind` out".to_string()
        }
        EngineError::NoHookExport { version, .. } => {
            format!("build it with aw-sdk and #[aw::hook] or #[aw::tools], against aw:hooks@{version}")
        }
        EngineError::Manifest(error) | EngineError::Settings(error) => manifest_help(error),
        EngineError::UnsupportedImport { .. } => "rebuild it against the current aw-sdk".to_string(),
        EngineError::RemovedImport { .. } => "rebuild it against the current aw-sdk and drop any use of aw::grants; \
             a hook that reads file: URLs needs an `fs` grant instead"
            .to_string(),
        EngineError::InvalidMetadata { source, .. } if source.needs_newer_aw() => NEWER_AW.to_string(),
        EngineError::InvalidMetadata { .. } => {
            "rebuild the component with aw-sdk, which writes its aw:metadata section".to_string()
        }
        EngineError::NoDriver => "add a hook that runs the agent loop:\nkind = \"driver\"".to_string(),
        EngineError::InvalidComponent { .. } => {
            "rebuild the component: the file may be truncated or corrupt".to_string()
        }
        EngineError::Link { .. } => "rebuild the component against the current aw-sdk".to_string(),
        EngineError::Preopen { path, .. } => format!("check that {} is readable", path.display()),
        EngineError::Read { path, .. } => format!("check that {} exists and is readable", path.display()),
        EngineError::Write { path, .. } => {
            format!("check that {} is writable, or move it with a path flag", dir_of(path))
        }
        EngineError::SessionInUse { .. } => {
            "another aw is using this session: close it, or start a new session".to_string()
        }
        EngineError::NoSession { .. } => LIST_SESSIONS.to_string(),
        EngineError::Record(SessionRecordError::UnknownVersion { .. }) => {
            "update aw: a newer version wrote this session's record; or start a new session".to_string()
        }
        EngineError::Record(_) => "the session cannot be resumed; start a new one".to_string(),
        EngineError::Conversation(error) => match error {
            ConversationError::Io { path, .. } => {
                format!("check that {} is writable, or move it with a path flag", dir_of(path))
            }
            ConversationError::MissingHeader { path } => format!(
                "the log was changed outside aw: restore its first line, {{\"version\":1}}, in {}, or start a new session",
                path.display()
            ),
            ConversationError::UnknownVersion { .. } => {
                "a newer aw wrote this session: use that aw, or start a new session".to_string()
            }
            ConversationError::CorruptLine { path, line, .. } => format!(
                "the log was changed outside aw: restore line {line} of {}, or start a new session",
                path.display()
            ),
            ConversationError::MissingBlob { path, .. } | ConversationError::BlobMismatch { path, .. } => format!(
                "the session's files were changed outside aw: restore {}, or start a new session",
                path.display()
            ),
        },
        EngineError::HookFailed(failure) => match failure.reason {
            FailureReason::MemoryLimit { limit_mb } => format!(
                "raise the hook's memory cap:\nlimits = {{ memory_mb = {} }}",
                limit_mb.saturating_mul(2).min(4096)
            ),
            FailureReason::Deadline { limit_ms } => format!(
                "raise the hook's deadline:\nlimits = {{ call_timeout_ms = {} }}",
                limit_ms.saturating_mul(2).min(3_600_000)
            ),
            // One call passes as much as the memory cap, up to 128 MiB.
            FailureReason::TransferLimit { limit_mb } if limit_mb < 128 => format!(
                "have the hook pass less in one call, or raise its memory cap, which bounds one call too:\nlimits = {{ memory_mb = {} }}",
                limit_mb.saturating_mul(2).min(128)
            ),
            FailureReason::TransferLimit { .. } => {
                "have the hook pass the data in smaller pieces; no limit raises this bound".to_string()
            }
            FailureReason::HandleLimit { .. } => {
                "this is a bug in the component: it keeps files, requests, streams or calls open without closing them"
                    .to_string()
            }
            FailureReason::Trap { .. } => "this is a bug in the component; run with -v to see the trap".to_string(),
            FailureReason::Refused { .. } => REVIEW_FILE.to_string(),
            FailureReason::Unpinned { .. } => PIN_AGAIN.to_string(),
        },
        EngineError::DuplicateTool { .. } => {
            "give one of the tools another name, if its hook has a setting for it, or remove one of the hooks; a tools stack offers each name once"
                .to_string()
        }
        EngineError::DriverFailed { .. } => "check the hooks the driver calls, or the session log".to_string(),
        EngineError::NeedsTerminal { .. } => {
            "run aw in a terminal, or give the hook's answers another way, such as a gate that allows the tools you trust"
                .to_string()
        }
        EngineError::Fetch(error) => fetch_help(error),
        EngineError::UnpinnedDefault { .. } => {
            "install a release of aw, or build the default components and point aw at them:\nmake guest && export AW_DEV_COMPONENTS=$PWD/target/wasm32-wasip3/release"
                .to_string()
        }
        EngineError::NeedsRestart { .. } => "restart aw to load the changed manifest".to_string(),
        EngineError::Start(failure) => match failure.reason {
            FailureReason::Trap { .. } => {
                "fix what keeps the hook from starting, then save the manifest again; run with -v to see why".to_string()
            }
            FailureReason::Refused { .. } => REVIEW_FILE.to_string(),
            FailureReason::Unpinned { .. } => PIN_AGAIN.to_string(),
            _ => "raise the hook's limits in the manifest, then save it again".to_string(),
        },
    };
    Some(help)
}

fn fetch_help(error: &FetchError) -> String {
    let registry = &error.registry;
    match &error.failure {
        FetchFailure::Unreachable { .. } => {
            format!("check your network connection and that {registry} is up, then run aw again")
        }
        FetchFailure::Denied { authenticated: false } if error.source_ref.starts_with("aw:") => {
            "aw's components are public, so this one or this version is not published: check the name and version, or use components built from source:\nmake guest && export AW_DEV_COMPONENTS=$PWD/target/wasm32-wasip3/release"
                .to_string()
        }
        FetchFailure::Denied { authenticated: false } => format!(
            "registries refuse names they do not have as well as private ones, so check the source first; if the component is private, give aw a token:\nexport AW_REGISTRY_AUTH={registry}=<token>"
        ),
        FetchFailure::Denied { authenticated: true } => {
            format!("check that the token for {registry} in AW_REGISTRY_AUTH is valid and can read the component")
        }
        FetchFailure::NotFound { pinned: false } => {
            "check the source's name and tag; aw's own components look like `aw:tools-fs@0.2`".to_string()
        }
        FetchFailure::NotFound { pinned: true } => {
            "pin the component the registry has now, after checking why it changed:\naw update".to_string()
        }
        FetchFailure::Status { .. } => format!("try again later, or check {registry}'s status"),
        FetchFailure::Tampered { .. } | FetchFailure::Oversized { .. } => {
            "aw kept none of it; run aw again to retry, and if it repeats, stop using this registry until you know why"
                .to_string()
        }
        FetchFailure::NotAComponent { .. } => {
            "push the component as an OCI artifact with one `application/wasm` layer".to_string()
        }
        FetchFailure::TooLarge { .. } => {
            "check that the source names the component you meant; a component this large is not one aw runs"
                .to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use aw_data::{Digest, HookKind};
    use aw_engine::HookRef;

    use super::*;
    use crate::explain::ERRORS;

    fn location() -> Location {
        Location {
            path: PathBuf::from("/home/me/project/aw.toml"),
            line: 3,
            column: 1,
            excerpt: vec![(3, "[[hook]]".to_string()), (4, "name = \"model\"".to_string())],
        }
    }

    fn hook() -> HookRef {
        HookRef {
            name: "model".to_string(),
            location: Some(Box::new(location())),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_resolved_path_is_shown_relative_to_a_linked_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let env = ProcessEnv::new(&link);
        assert_eq!(display_path(&link.join(".mcp.json"), &env), ".mcp.json");
        assert_eq!(display_path(&real.join(".mcp.json"), &env), ".mcp.json");
        assert_eq!(display_path(&real, &env), ".");
        assert_eq!(display_path(Path::new("/elsewhere/x"), &env), "/elsewhere/x");
    }

    fn io() -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, "permission denied")
    }

    fn path() -> PathBuf {
        PathBuf::from("/tmp/x")
    }

    fn failure(reason: FailureReason) -> AwError {
        AwError::Engine(EngineError::HookFailed(HookFailure { hook: hook(), reason }))
    }

    /// One instance of every error, with its code, class and a phrase its fix
    /// must contain.
    fn every_error() -> Vec<(AwError, &'static str, ExitClass, &'static str)> {
        use ExitClass::*;
        let m = |error| AwError::Manifest(error);
        let e = |error| AwError::Engine(error);
        let digest = Digest::of(b"x");
        vec![
            (
                m(ManifestError::Read {
                    path: path(),
                    source: io(),
                }),
                "AW0100",
                Usage,
                "readable",
            ),
            (
                m(ManifestError::Syntax {
                    message: "expected `=`".into(),
                    location: location(),
                }),
                "AW0101",
                Usage,
                "TOML syntax",
            ),
            (
                m(ManifestError::Invalid {
                    message: "unknown field".into(),
                    location: location(),
                }),
                "AW0102",
                Usage,
                "docs/03-manifests.md",
            ),
            (
                m(ManifestError::InvalidTerminal {
                    message: "`osc` is \"auto\", \"on\" or \"off\", not \"always\"".into(),
                    location: location(),
                }),
                "AW0145",
                Usage,
                "{state}, {manifest}",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "cargo".into(),
                    path: aw_data::ConfigPath::key("program"),
                    problem: Box::new(aw_data::ConfigProblem::Type {
                        takes: aw_data::ConfigType::List(Box::new(aw_data::ConfigType::String)),
                        found: "a string",
                        doc: "The program to run, and any arguments that come first.".into(),
                        example: "[\"…\"]".into(),
                    }),
                    location: Some(Box::new(location())),
                }),
                "AW0146",
                Usage,
                "write it as `program = [\"…\"]`",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "usage".into(),
                    path: aw_data::ConfigPath::key("prices")
                        .child("claude-opus-5-5")
                        .child("inptu"),
                    problem: Box::new(aw_data::ConfigProblem::Unknown {
                        declared: vec!["input".into(), "output".into()],
                    }),
                    location: Some(Box::new(location())),
                }),
                "AW0147",
                Usage,
                "use one of: input, output",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "usage".into(),
                    path: aw_data::ConfigPath::key("plugin").child("x"),
                    problem: Box::new(aw_data::ConfigProblem::Unknown { declared: Vec::new() }),
                    location: None,
                }),
                "AW0147",
                Usage,
                "remove `x`: `plugin` takes no keys",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "fetch".into(),
                    path: aw_data::ConfigPath::key("headers")
                        .child("api.github.com")
                        .child("Authorization"),
                    problem: Box::new(aw_data::ConfigProblem::Type {
                        takes: aw_data::ConfigType::Secret,
                        found: "a whole number",
                        doc: "Headers by host.".into(),
                        example: "{ env = \"NAME\" }".into(),
                    }),
                    location: Some(Box::new(location())),
                }),
                "AW0148",
                Usage,
                "write it as `headers.\"api.github.com\".Authorization = { env = \"NAME\" }`. `headers`: Headers by host.",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "usage".into(),
                    path: aw_data::ConfigPath::key("fields").item(1),
                    problem: Box::new(aw_data::ConfigProblem::NotOneOf {
                        takes: aw_data::ConfigType::Enum(vec!["tokens".into(), "cost".into()]),
                        doc: "The fields.".into(),
                        example: "\"tokens\"".into(),
                    }),
                    location: Some(Box::new(location())),
                }),
                "AW0148",
                Usage,
                "write each item as \"tokens\". `fields`: The fields.",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "usage".into(),
                    path: aw_data::ConfigPath::key("prices").child("m").child("output"),
                    problem: Box::new(aw_data::ConfigProblem::Missing {
                        takes: aw_data::ConfigType::Float,
                        doc: "Prices per model.".into(),
                        example: "1.0".into(),
                    }),
                    location: Some(Box::new(location())),
                }),
                "AW0148",
                Usage,
                "write it as `prices.m.output = 1.0`",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "fetch".into(),
                    path: aw_data::ConfigPath::key("headers")
                        .child("api.github.com")
                        .child("Authorization"),
                    problem: Box::new(aw_data::ConfigProblem::MalformedSecret {
                        reason: aw_data::MalformedReason::ExtraKeys(vec!["prefix".into()]),
                    }),
                    location: Some(Box::new(location())),
                }),
                "AW0149",
                Usage,
                aw_data::SECRET_FIX,
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "fetch".into(),
                    path: aw_data::ConfigPath::key("user_agent"),
                    problem: Box::new(aw_data::ConfigProblem::SecretNotAllowed {
                        var: "GH_TOKEN".into(),
                        takes: aw_data::ConfigType::String,
                        secret_positions: vec!["headers.*.*".into()],
                    }),
                    location: Some(Box::new(location())),
                }),
                "AW0150",
                Usage,
                "write a literal value (a string), or put the secret where the component takes one: headers.*.*",
            ),
            (
                m(ManifestError::InvalidConfig {
                    hook: "skills".into(),
                    path: aw_data::ConfigPath::key("dirs").item(0),
                    problem: Box::new(aw_data::ConfigProblem::SecretNotAllowed {
                        var: "DIR".into(),
                        takes: aw_data::ConfigType::String,
                        secret_positions: Vec::new(),
                    }),
                    location: None,
                }),
                "AW0150",
                Usage,
                "the hook's component takes no secrets in its config",
            ),
            (
                m(ManifestError::InvalidSecretFormat {
                    hook: "fetch".into(),
                    path: aw_data::ConfigPath::key("headers").child("h").child("Authorization"),
                    problem: aw_data::FormatProblem::SeveralPlaceholders,
                    location: Some(Box::new(location())),
                }),
                "AW0151",
                Usage,
                "write a literal brace as {{ or }}",
            ),
            (
                m(ManifestError::NotInFile {
                    edit: "set-config",
                    hook: "context".into(),
                    below: true,
                    known: vec!["llm".into()],
                }),
                "AW0142",
                Usage,
                "replace = true",
            ),
            (
                m(ManifestError::NotInFile {
                    edit: "set-config",
                    hook: "nope".into(),
                    below: false,
                    known: vec!["llm".into(), "fs".into()],
                }),
                "AW0142",
                Usage,
                "name one of the file's hooks: llm, fs",
            ),
            (
                m(ManifestError::UnsupportedVersion {
                    found: 2,
                    location: location(),
                }),
                "AW0103",
                Usage,
                "manifest = 1",
            ),
            (
                m(ManifestError::NeedsNewerAw {
                    requires: ">=0.9".into(),
                    location: location(),
                }),
                "AW0117",
                Usage,
                "update aw",
            ),
            (
                m(ManifestError::NameTaken {
                    name: "gate".into(),
                    below: "a default hook".into(),
                    location: Some(location()),
                }),
                "AW0118",
                Usage,
                "replace = true",
            ),
            (
                m(ManifestError::NotBelow {
                    name: "gaet".into(),
                    field: "replace",
                    known: vec!["driver".into(), "gate".into()],
                    location: Some(Box::new(location())),
                }),
                "AW0119",
                Usage,
                "driver, gate",
            ),
            (
                m(ManifestError::NotBelow {
                    name: "shell".into(),
                    field: "remove",
                    known: Vec::new(),
                    location: None,
                }),
                "AW0119",
                Usage,
                "below: none",
            ),
            (
                m(ManifestError::ReservedName {
                    name: "devtools:lint".into(),
                    location: location(),
                }),
                "AW0129",
                Usage,
                "`devtools-lint`",
            ),
            (
                m(ManifestError::DuplicateName {
                    name: "a".into(),
                    location: location(),
                }),
                "AW0104",
                Usage,
                "unique",
            ),
            (
                m(ManifestError::UnknownKind {
                    kind: "x".into(),
                    location: location(),
                }),
                "AW0105",
                Usage,
                "driver, input",
            ),
            (
                m(ManifestError::MissingSource {
                    hook: "a".into(),
                    location: location(),
                }),
                "AW0106",
                Usage,
                "path = ",
            ),
            (
                m(ManifestError::InvalidSource {
                    hook: "a".into(),
                    message: "no tag".into(),
                    location: location(),
                }),
                "AW0107",
                Usage,
                "source = \"aw:",
            ),
            (
                m(ManifestError::UnknownStack {
                    hook: "a".into(),
                    kind: HookKind::Model,
                    stack: "cheap".into(),
                    location: location(),
                }),
                "AW0108",
                Usage,
                "stack = \"cheap\"",
            ),
            (
                m(ManifestError::InvalidName {
                    name: "A B".into(),
                    location: location(),
                }),
                "AW0109",
                Usage,
                "rename",
            ),
            (
                m(ManifestError::InvalidGrant {
                    hook: "a".into(),
                    message: "x".into(),
                    location: location(),
                }),
                "AW0110",
                Usage,
                "permissions = ",
            ),
            (
                m(ManifestError::InvalidLimit {
                    hook: "a".into(),
                    message: "x".into(),
                    location: location(),
                }),
                "AW0111",
                Usage,
                "memory_mb",
            ),
            (
                m(ManifestError::NoDriver { path: path() }),
                "AW0112",
                Usage,
                "kind = \"driver\"",
            ),
            (
                m(ManifestError::MultipleDrivers {
                    first: "a".into(),
                    second: "b".into(),
                    location: None,
                }),
                "AW0113",
                Usage,
                "remove `b`",
            ),
            (
                m(ManifestError::MissingSecret {
                    hook: "a".into(),
                    var: "KEY".into(),
                    path: aw_data::ConfigPath::key("api_key"),
                    location: Box::new(location()),
                }),
                "AW0114",
                Usage,
                "export KEY=",
            ),
            (
                m(ManifestError::InvalidDigest {
                    hook: "a".into(),
                    location: location(),
                }),
                "AW0115",
                Usage,
                "64 lowercase hex",
            ),
            (
                m(ManifestError::DriverStack {
                    hook: "a".into(),
                    location: location(),
                }),
                "AW0116",
                Usage,
                "remove `driver`",
            ),
            (
                m(ManifestError::GrantPathMissing {
                    hook: "a".into(),
                    path: path(),
                    location: location(),
                }),
                "AW0404",
                NotFound,
                "create the directory",
            ),
            (
                m(ManifestError::AddedDirMissing { path: path() }),
                "AW0404",
                NotFound,
                "given with --add-dir",
            ),
            (
                m(ManifestError::AddedDirPath { path: path() }),
                "AW0143",
                Usage,
                "guest = \"/work\"",
            ),
            (
                AwError::AddDirNotTaken { path: path() },
                "AW0162",
                Usage,
                "{ host = \"{add-dir}\", mode = \"rw\" }",
            ),
            (
                m(ManifestError::GrantGuestPath {
                    path: path(),
                    hook: "a".into(),
                    location: location(),
                }),
                "AW0143",
                Usage,
                "guest = \"/work\"",
            ),
            (
                m(ManifestError::DuplicateGuestPath {
                    hook: "a".into(),
                    guest: "/work".into(),
                    location: location(),
                }),
                "AW0144",
                Usage,
                "different `guest` path",
            ),
            (
                m(ManifestError::UnknownPlaceholder {
                    hook: "a".into(),
                    placeholder: "{config}".into(),
                    location: location(),
                }),
                "AW0160",
                Usage,
                "{home}/.agents/skills",
            ),
            (
                m(ManifestError::NoHomeForGrant {
                    hook: "a".into(),
                    location: location(),
                }),
                "AW0161",
                Usage,
                "set HOME",
            ),
            (
                m(ManifestError::InvalidHttpPattern {
                    hook: "a".into(),
                    grant: "*:*".into(),
                    reason: "any host on any port".into(),
                    location: location(),
                }),
                "AW0180",
                Usage,
                "\"*.example.com:443\"",
            ),
            (
                m(ManifestError::InvalidScheme {
                    hook: "a".into(),
                    scheme: "HTTP".into(),
                    location: location(),
                }),
                "AW0181",
                Usage,
                "schemes = [\"http\"]",
            ),
            (
                m(ManifestError::PluginProgramOutside {
                    plugin: "p".into(),
                    program: "./../x".into(),
                    location: location(),
                }),
                "AW0170",
                Usage,
                "./bin/server",
            ),
            (
                m(ManifestError::PluginSource { location: location() }),
                "AW0171",
                Usage,
                "name = \"devtools\"",
            ),
            (
                m(ManifestError::UnknownPluginHook {
                    plugin: "p".into(),
                    hook: "x".into(),
                    ships: Box::new(["lint".into()]),
                    location: location(),
                }),
                "AW0172",
                Usage,
                "it ships: lint",
            ),
            (
                m(ManifestError::PluginMcpInvalid {
                    plugin: "p".into(),
                    message: "x".into(),
                    location: location(),
                }),
                "AW0321",
                Integrity,
                "mcp = false",
            ),
            (
                m(ManifestError::PluginHookInvalid {
                    plugin: "p".into(),
                    hook: "`x`".into(),
                    message: "x".into(),
                    location: location(),
                }),
                "AW0322",
                Integrity,
                "dev.prettysmart.aw",
            ),
            (
                m(ManifestError::InvalidPlugin {
                    plugin: "p".into(),
                    message: "x".into(),
                    location: location(),
                }),
                "AW0323",
                Integrity,
                "Agent Plugins 1.0.0",
            ),
            (
                m(ManifestError::PluginIgnored {
                    plugin: "p".into(),
                    message: "x".into(),
                    location: location(),
                }),
                "AW0324",
                Integrity,
                "nothing to do",
            ),
            (
                m(ManifestError::PluginChanged {
                    plugin: "p".into(),
                    location: location(),
                }),
                "AW0325",
                Integrity,
                "aw update",
            ),
            (
                m(ManifestError::PluginMissing {
                    path: "/p".into(),
                    location: location(),
                }),
                "AW0408",
                NotFound,
                "`[[plugin]]` entry",
            ),
            (
                AwError::Locate(LocateError::NoManifest { searched: vec![] }),
                "AW0120",
                Usage,
                "-m <path>",
            ),
            (AwError::Home(HomeError::NoHome), "AW0121", Usage, "AW_HOME"),
            (AwError::CurrentDir(io()), "AW0210", Runtime, "directory"),
            (AwError::Startup(io()), "AW0211", Runtime, "resource limits"),
            (
                e(EngineError::Runtime(wasmtime_error())),
                "AW0200",
                Runtime,
                "report it",
            ),
            (
                failure(FailureReason::Trap {
                    detail: "unreachable".into(),
                }),
                "AW0201",
                Runtime,
                "-v",
            ),
            (
                failure(FailureReason::MemoryLimit { limit_mb: 32 }),
                "AW0202",
                Runtime,
                "memory_mb = 64",
            ),
            (
                failure(FailureReason::Deadline { limit_ms: 200 }),
                "AW0203",
                Runtime,
                "call_timeout_ms = 400",
            ),
            (
                failure(FailureReason::TransferLimit { limit_mb: 32 }),
                "AW0242",
                Runtime,
                "memory_mb = 64",
            ),
            (
                failure(FailureReason::TransferLimit { limit_mb: 128 }),
                "AW0242",
                Runtime,
                "smaller pieces",
            ),
            (
                failure(FailureReason::HandleLimit { limit: 4096 }),
                "AW0243",
                Runtime,
                "without closing them",
            ),
            (
                failure(FailureReason::Refused {
                    why: "the contents of .mcp.json are not those you approved".into(),
                }),
                "AW0238",
                Runtime,
                "/reload",
            ),
            (
                failure(FailureReason::Unpinned {
                    why: "plugin `p` changed since it was pinned in the lock file".into(),
                }),
                "AW0231",
                Runtime,
                "aw update",
            ),
            (
                e(EngineError::DuplicateTool {
                    tool: "lookup".into(),
                    first: hook(),
                    second: hook(),
                }),
                "AW0154",
                Usage,
                "offers each name once",
            ),
            (
                e(EngineError::DriverFailed {
                    hook: hook(),
                    message: "boom".into(),
                }),
                "AW0204",
                Runtime,
                "session log",
            ),
            (
                e(EngineError::Write {
                    path: path(),
                    source: io(),
                }),
                "AW0205",
                Runtime,
                "writable",
            ),
            (
                e(EngineError::Read {
                    path: path(),
                    source: io(),
                }),
                "AW0225",
                Runtime,
                "readable",
            ),
            (
                AwError::Io {
                    action: FileAction::Read,
                    path: path(),
                    source: io(),
                },
                "AW0225",
                Runtime,
                "readable",
            ),
            (
                AwError::from(HarnessError::Io {
                    action: FileAction::Read,
                    path: path(),
                    source: io(),
                }),
                "AW0225",
                Runtime,
                "readable",
            ),
            (AwError::Terminal(io()), "AW0226", Runtime, "in a terminal"),
            (
                e(EngineError::SessionInUse { dir: path() }),
                "AW0221",
                Runtime,
                "another aw is using this session: close it, or start a new session",
            ),
            (
                e(EngineError::NoSession { id: "0193f3c2".into() }),
                "AW0409",
                NotFound,
                "aw ls --sessions",
            ),
            (
                AwError::NoLastSession { manifest: None },
                "AW0409",
                NotFound,
                "aw ls --sessions",
            ),
            (
                AwError::UnrecordedSession { id: "0193f3c2".into() },
                "AW0409",
                NotFound,
                "aw ls --sessions",
            ),
            (
                AwError::AmbiguousSession {
                    prefix: "0193f3c2".into(),
                    ids: vec!["0193f3c2-a".into(), "0193f3c2-b".into()],
                },
                "AW0508",
                Usage,
                "aw --resume 0193f3c2-b",
            ),
            (
                AwError::SessionManifest {
                    id: "0193f3c2-a".into(),
                    named: path(),
                    recorded: path(),
                },
                "AW0509",
                Usage,
                "aw --resume 0193f3c2-a",
            ),
            (
                e(EngineError::Record(SessionRecordError::UnknownVersion {
                    path: path(),
                    version: 2,
                })),
                "AW0155",
                Usage,
                "update aw",
            ),
            (
                e(EngineError::Record(SessionRecordError::Invalid {
                    path: path(),
                    reason: "eof".into(),
                })),
                "AW0155",
                Usage,
                "start a new one",
            ),
            (
                e(EngineError::Conversation(ConversationError::CorruptLine {
                    path: path(),
                    line: 3,
                    reason: "expected value".into(),
                })),
                "AW0314",
                Integrity,
                "restore line 3 of",
            ),
            (
                e(EngineError::Conversation(ConversationError::MissingHeader {
                    path: path(),
                })),
                "AW0314",
                Integrity,
                "{\"version\":1}",
            ),
            (
                e(EngineError::Conversation(ConversationError::UnknownVersion {
                    path: path(),
                    version: 2,
                })),
                "AW0314",
                Integrity,
                "a newer aw",
            ),
            (
                e(EngineError::Conversation(ConversationError::MissingBlob {
                    hash: "ab".into(),
                    path: path(),
                })),
                "AW0315",
                Integrity,
                "restore",
            ),
            (
                e(EngineError::Conversation(ConversationError::BlobMismatch {
                    path: path(),
                })),
                "AW0315",
                Integrity,
                "restore",
            ),
            (
                AwError::Lock(LockError::Io {
                    action: FileAction::Write,
                    path: path(),
                    source: io(),
                }),
                "AW0206",
                Runtime,
                "writable",
            ),
            (
                e(EngineError::ComponentRead {
                    hook: hook(),
                    path: path(),
                    source: io(),
                }),
                "AW0207",
                Runtime,
                "readable",
            ),
            (
                e(EngineError::Link {
                    hook: hook(),
                    source: wasmtime_error(),
                }),
                "AW0208",
                Runtime,
                "current aw-sdk",
            ),
            (
                e(EngineError::Preopen {
                    hook: hook(),
                    path: path(),
                    source: wasmtime_error(),
                }),
                "AW0209",
                Runtime,
                "readable",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Http {
                        authority: "api.example.com:443".into(),
                    },
                }),
                "AW0213",
                Runtime,
                "http = [\"api.example.com:443\"]",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::HttpAddress {
                        authority: "intranet.example.com:443".into(),
                        address: "10.0.0.5".parse().unwrap(),
                        reason: "a private address",
                    },
                }),
                "AW0270",
                Runtime,
                "http = [\"intranet.example.com:443\"]",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::HttpScheme {
                        scheme: "http".into(),
                        authority: "localhost:11434".into(),
                    },
                }),
                "AW0271",
                Runtime,
                "schemes = [\"http\"]",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Process { program: "sh".into() },
                }),
                "AW0216",
                Runtime,
                "process = [\"sh\"]",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::ConversationWrite,
                }),
                "AW0220",
                Runtime,
                "conversation = \"write\"",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Status { lines: 1, granted: 0 },
                }),
                "AW0222",
                Runtime,
                "permissions = { status = 1 }",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Status { lines: 3, granted: 2 },
                }),
                "AW0222",
                Runtime,
                "permissions = { status = 3 }",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Terminal,
                }),
                "AW0223",
                Runtime,
                "permissions = { terminal = true }",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::ProcessDirectory { program: "git".into() },
                }),
                "AW0224",
                Runtime,
                "permissions = { fs = [{ host = \"{cwd}\" }] }",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Manifest,
                }),
                "AW0233",
                Runtime,
                "permissions = { manifest = true }",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Suggest,
                }),
                "AW0237",
                Runtime,
                "permissions = { suggest = true }",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::Stdio,
                }),
                "AW0240",
                Runtime,
                "permissions = { stdio = true }",
            ),
            (
                AwError::Denied(Denial {
                    hook: hook(),
                    capability: DeniedCapability::StdioUnavailable,
                }),
                "AW0241",
                Runtime,
                "aw -s",
            ),
            (
                AwError::ManifestEditDenied {
                    hook: "manifest".into(),
                    target: "manifest".into(),
                    reason: "it is its own entry",
                },
                "AW0234",
                Runtime,
                "edit that entry in the manifest file yourself",
            ),
            (
                AwError::ManifestConflict {
                    path: "aw.toml".into(),
                    held: false,
                },
                "AW0235",
                Runtime,
                "make the edit again",
            ),
            (
                AwError::ManifestConflict {
                    path: "aw.toml".into(),
                    held: true,
                },
                "AW0235",
                Runtime,
                "wait for the other edit to finish",
            ),
            (
                AwError::NothingToUndo { path: "aw.toml".into() },
                "AW0236",
                Runtime,
                "edit the manifest file",
            ),
            (
                AwError::ManifestUntrusted {
                    path: "aw.toml".into(),
                    chosen: false,
                },
                "AW0152",
                Usage,
                "aw trust",
            ),
            (
                AwError::ManifestUntrusted {
                    path: "aw.toml".into(),
                    chosen: true,
                },
                "AW0152",
                Usage,
                "aw trust --yes",
            ),
            (
                AwError::ManifestDeclined { path: "aw.toml".into() },
                "AW0153",
                Usage,
                "aw check",
            ),
            (
                e(EngineError::DigestMismatch {
                    hook: hook(),
                    expected: digest,
                    actual: digest,
                    pinned_by: PinnedBy::Lock,
                }),
                "AW0301",
                Integrity,
                "aw update",
            ),
            (
                e(EngineError::DigestMismatch {
                    hook: hook(),
                    expected: digest,
                    actual: digest,
                    pinned_by: PinnedBy::Manifest,
                }),
                "AW0302",
                Integrity,
                "update the manifest, then pin the new digest with `aw update`:\nsha256 = ",
            ),
            (
                e(EngineError::DigestMismatch {
                    hook: hook(),
                    expected: digest,
                    actual: digest,
                    pinned_by: PinnedBy::Release,
                }),
                "AW0302",
                Integrity,
                "reinstall aw",
            ),
            (
                e(EngineError::NotAComponent {
                    hook: hook(),
                    path: path(),
                }),
                "AW0303",
                Integrity,
                "wasm32-wasip3",
            ),
            (
                e(EngineError::Wasi02 {
                    hook: hook(),
                    import: "wasi:io/streams@0.2.0".into(),
                }),
                "AW0304",
                Integrity,
                "build it as a WASI 0.3 component for the wasm32-wasip3 target",
            ),
            (
                e(EngineError::MissingExport {
                    hook: hook(),
                    kind: HookKind::Model,
                    interface: "aw:hooks/model@0.2.0".into(),
                }),
                "AW0305",
                Integrity,
                "`kind`",
            ),
            (
                e(EngineError::NoHookExport {
                    hook: hook(),
                    version: "0.2.0",
                }),
                "AW0310",
                Integrity,
                "aw:hooks@0.2.0",
            ),
            (
                e(EngineError::Manifest(Box::new(ManifestError::NoDriver {
                    path: path(),
                }))),
                "AW0112",
                Usage,
                "kind = \"driver\"",
            ),
            (
                e(EngineError::UnsupportedImport {
                    hook: hook(),
                    import: "x:y/z".into(),
                }),
                "AW0306",
                Integrity,
                "current aw-sdk",
            ),
            (
                e(EngineError::RemovedImport {
                    hook: hook(),
                    import: "aw:host/grants@0.1.0".into(),
                    reason: "every grant is now enforced by aw, so hooks no longer read their grants",
                }),
                "AW0326",
                Integrity,
                "drop any use of aw::grants",
            ),
            (
                e(EngineError::InvalidComponent {
                    hook: hook(),
                    source: wasmtime_error(),
                }),
                "AW0307",
                Integrity,
                "rebuild",
            ),
            (
                AwError::Lock(LockError::Invalid {
                    message: "x".into(),
                    location: location(),
                }),
                "AW0308",
                Integrity,
                "aw update",
            ),
            (
                AwError::Locate(LocateError::NotFound { path: path() }),
                "AW0401",
                NotFound,
                "-m/--manifest",
            ),
            (
                AwError::Locate(LocateError::NamedNotFound {
                    name: "work".into(),
                    dir: path(),
                    available: vec!["home".into()],
                }),
                "AW0402",
                NotFound,
                "home",
            ),
            (
                e(EngineError::ComponentNotFound {
                    hook: hook(),
                    path: path(),
                }),
                "AW0403",
                NotFound,
                "`path`",
            ),
            (
                AwError::Usage(UsageError::UnexpectedArgument {
                    value: "x".into(),
                    command: None,
                }),
                "AW0500",
                Usage,
                "aw --help",
            ),
            (
                e(EngineError::NeedsTerminal { hook: hook() }),
                "AW0501",
                Usage,
                "in a terminal",
            ),
            (
                AwError::ManifestExists { path: path() },
                "AW0122",
                Usage,
                "aw init --global",
            ),
            (
                AwError::MissingKey {
                    provider: "Anthropic".into(),
                    var: "ANTHROPIC_API_KEY".into(),
                },
                "AW0123",
                Usage,
                "export ANTHROPIC_API_KEY",
            ),
            (
                AwError::HookExists {
                    name: "gate".into(),
                    manifest: path(),
                },
                "AW0124",
                Usage,
                "--name",
            ),
            (
                AwError::from(HarnessError::InvalidCase {
                    message: "x".into(),
                    location: location(),
                }),
                "AW0125",
                Usage,
                "docs/05-writing-hooks.md",
            ),
            (
                AwError::from(HarnessError::NoModel { path: path() }),
                "AW0126",
                Usage,
                "--record -m",
            ),
            (
                AwError::InvalidManifestName { name: "W".into() },
                "AW0127",
                Usage,
                "--global work",
            ),
            (
                AwError::BuildFailed { path: path() },
                "AW0212",
                Runtime,
                "rustup target add",
            ),
            (
                AwError::TestsFailed { failed: 1, total: 2 },
                "AW0214",
                Runtime,
                ".golden",
            ),
            (AwError::Cargo { source: io() }, "AW0215", Runtime, "rustup"),
            (
                e(EngineError::InvalidMetadata {
                    hook: hook(),
                    source: metadata_error(),
                }),
                "AW0309",
                Integrity,
                "aw:metadata",
            ),
            (
                AwError::Inspect(InspectError::Metadata {
                    path: path(),
                    source: metadata_error(),
                }),
                "AW0309",
                Integrity,
                "aw-sdk",
            ),
            (
                e(EngineError::InvalidMetadata {
                    hook: hook(),
                    source: aw_data::MetadataError::Version { found: 2 },
                }),
                "AW0316",
                Integrity,
                "update aw",
            ),
            (
                AwError::Inspect(InspectError::Metadata {
                    path: path(),
                    source: aw_data::MetadataError::Requires(aw_data::RequiresError::Unmet {
                        requires: ">=0.9".into(),
                    }),
                }),
                "AW0316",
                Integrity,
                "update aw",
            ),
            (
                AwError::NoHookExport { path: path() },
                "AW0318",
                Integrity,
                "#[aw::hook]",
            ),
            (
                AwError::from(HarnessError::NoHook { path: path() }),
                "AW0318",
                Integrity,
                "#[aw::tools]",
            ),
            (
                AwError::NotACrate { path: path() },
                "AW0405",
                NotFound,
                "aw test <path>",
            ),
            (
                AwError::UnknownCode { code: "AW9".into() },
                "AW0406",
                NotFound,
                "docs/08-error-reference.md",
            ),
            (AwError::FirstRunNeedsTerminal, "AW0502", Usage, "aw init"),
            (
                AwError::from(HarnessError::SeveralKinds {
                    path: path(),
                    kinds: vec![HookKind::Gate, HookKind::Tools],
                }),
                "AW0503",
                Usage,
                "kind = \"gate\"",
            ),
            (
                AwError::KindNotExported {
                    path: path(),
                    kind: HookKind::Gate,
                },
                "AW0507",
                Usage,
                "aw inspect",
            ),
            (
                AwError::from(HarnessError::KindNotExported {
                    path: path(),
                    kind: HookKind::Gate,
                }),
                "AW0131",
                Usage,
                "`kind`",
            ),
            (
                AwError::InvalidEndpoint(InvalidEndpoint {
                    var: "OLLAMA_HOST".into(),
                    value: "::".into(),
                }),
                "AW0130",
                Usage,
                "export OLLAMA_HOST=",
            ),
            (
                AwError::NoSetup {
                    component: "./m.wasm".into(),
                },
                "AW0132",
                Usage,
                "setup(",
            ),
            (AwError::CrateExists { path: path() }, "AW0504", Usage, "another name"),
            (
                AwError::InvalidCrateName { name: "1x".into() },
                "AW0505",
                Usage,
                "aw new --kind gate",
            ),
            (
                AwError::CannotScaffold {
                    kind: HookKind::Driver,
                    middleware: true,
                },
                "AW0506",
                Usage,
                "no middleware",
            ),
            (
                AwError::InvalidSource {
                    message: "`aw:x` needs a version".into(),
                },
                "AW0107",
                Usage,
                "oci://",
            ),
            (
                AwError::InvalidProgramStatus(InvalidProgramStatus { value: "yes".into() }),
                "AW0156",
                Usage,
                "AW_PROGRAM_STATUS=off",
            ),
            (
                AwError::InvalidRegistryAuth {
                    message: "no token".into(),
                },
                "AW0128",
                Usage,
                "AW_REGISTRY_AUTH=ghcr.io=<token>",
            ),
            (
                fetch(FetchFailure::Unreachable { cause: "dns".into() }),
                "AW0217",
                Runtime,
                "network connection",
            ),
            (
                fetch(FetchFailure::Denied { authenticated: false }),
                "AW0218",
                Runtime,
                "not published",
            ),
            (
                fetch_from(
                    "oci://ghcr.io/someone/hook:1",
                    FetchFailure::Denied { authenticated: false },
                ),
                "AW0218",
                Runtime,
                "AW_REGISTRY_AUTH=ghcr.io=<token>",
            ),
            (
                fetch(FetchFailure::Denied { authenticated: true }),
                "AW0218",
                Runtime,
                "token for ghcr.io",
            ),
            (
                fetch(FetchFailure::Status { status: 500 }),
                "AW0219",
                Runtime,
                "try again",
            ),
            (
                fetch(FetchFailure::NotFound { pinned: false }),
                "AW0407",
                NotFound,
                "aw:tools-fs@0.2",
            ),
            (
                fetch(FetchFailure::NotFound { pinned: true }),
                "AW0407",
                NotFound,
                "aw update",
            ),
            (
                fetch(FetchFailure::Tampered {
                    expected: digest,
                    actual: Digest::of(b"y"),
                }),
                "AW0311",
                Integrity,
                "kept none",
            ),
            (
                fetch(FetchFailure::Oversized { size: 3 }),
                "AW0319",
                Integrity,
                "kept none",
            ),
            (
                fetch(FetchFailure::NotAComponent {
                    detail: "an image".into(),
                }),
                "AW0312",
                Integrity,
                "application/wasm",
            ),
            (
                fetch(FetchFailure::TooLarge {
                    size: 300 << 20,
                    max: 256 << 20,
                }),
                "AW0317",
                Integrity,
                "not one aw runs",
            ),
            (
                e(EngineError::UnpinnedDefault { hook: hook() }),
                "AW0313",
                Integrity,
                "AW_DEV_COMPONENTS",
            ),
            (
                m(ManifestError::UnknownSetting {
                    hook: "llm".into(),
                    key: "modle".into(),
                    declared: vec!["model".into(), "effort".into()],
                    location: Box::new(location()),
                }),
                "AW0133",
                Usage,
                "use one of: model, effort",
            ),
            (
                m(ManifestError::SettingCollision {
                    kind: "flag",
                    name: "model".into(),
                    first: "setting `llm.model`".into(),
                    second: "setting `router.model`".into(),
                    target: "router.model".into(),
                    location: Some(Box::new(location())),
                }),
                "AW0134",
                Usage,
                "model = \"router.model\"",
            ),
            (
                m(ManifestError::InvalidAlias {
                    name: "model".into(),
                    reason: "it names no hook".into(),
                    location: location(),
                }),
                "AW0135",
                Usage,
                "<hook>.<key>",
            ),
            (
                m(ManifestError::ShadowsBuiltin {
                    kind: "command",
                    name: "set".into(),
                    owner: "setting `llm.set`".into(),
                    location: None,
                }),
                "AW0136",
                Usage,
                "command = \"<new-name>\"",
            ),
            (
                m(ManifestError::SettingWidened {
                    hook: "llm".into(),
                    key: "model".into(),
                    what: "change while the session runs".into(),
                    location: Box::new(location()),
                }),
                "AW0137",
                Usage,
                "remove the entry",
            ),
            (
                AwError::Setting(SettingError::InvalidValue {
                    setting: "llm.effort".into(),
                    value: "max".into(),
                    expected: "one of low, high".into(),
                }),
                "AW0138",
                Usage,
                "aw --help",
            ),
            (
                AwError::Rejected(Rejection::Setting(SettingError::Reference {
                    setting: "llm.model".into(),
                })),
                "AW0139",
                Usage,
                "literal values",
            ),
            (
                AwError::Rejected(Rejection::Setting(SettingError::Unknown {
                    name: "modle".into(),
                    known: vec!["llm.model".into()],
                })),
                "AW0140",
                Usage,
                "use one of: llm.model",
            ),
            (
                AwError::Setting(SettingError::Locked {
                    setting: "agent.max_turns".into(),
                    reason: "its component does not allow it".into(),
                }),
                "AW0141",
                Usage,
                "hook `agent`'s config",
            ),
            (
                AwError::Rejected(Rejection::Recreate {
                    hook: hook(),
                    reason: FailureReason::Trap {
                        detail: "no dir".into(),
                    },
                }),
                "AW0227",
                Runtime,
                "change the setting again",
            ),
            (
                AwError::Rejected(Rejection::Command {
                    hook: "compact".into(),
                    command: "compact".into(),
                    message: "nothing to compact".into(),
                }),
                "AW0228",
                Runtime,
                "hook `compact`",
            ),
            (
                AwError::Rejected(Rejection::Ambiguous {
                    command: "dream".into(),
                    hooks: vec!["a".into(), "b".into()],
                }),
                "AW0229",
                Runtime,
                "dream = \"a:dream\"",
            ),
            (
                AwError::ReloadRefused {
                    changes: vec!["mcp: http api.github.com:443 (new)".into()],
                },
                "AW0230",
                Runtime,
                "restart aw to load the changed manifest",
            ),
            (
                AwError::ReloadFailed {
                    cause: Box::new(e(EngineError::Start(HookFailure {
                        hook: hook(),
                        reason: FailureReason::Trap {
                            detail: "unreachable".into(),
                        },
                    }))),
                },
                "AW0231",
                Runtime,
                "fix what keeps the hook from starting",
            ),
            (
                e(EngineError::NeedsRestart {
                    reasons: vec!["the driver `driver` changes".into()],
                }),
                "AW0231",
                Runtime,
                "restart aw",
            ),
            (
                AwError::WatchFailed {
                    path: "aw.toml".into(),
                    source: io::Error::other("gone"),
                },
                "AW0232",
                Runtime,
                "/reload",
            ),
            (
                e(EngineError::InvalidMetadata {
                    hook: hook(),
                    source: aw_data::MetadataError::InvalidSetting {
                        key: "model".into(),
                        reason: "its default is not a string".into(),
                    },
                }),
                "AW0320",
                Integrity,
                "rebuild",
            ),
            (AwError::Interrupted, "AW0600", Interrupted, ""),
        ]
    }

    #[test]
    fn setting_messages_say_what_was_refused() {
        let error = AwError::Rejected(Rejection::Setting(SettingError::InvalidValue {
            setting: "llm.effort".into(),
            value: "max".into(),
            expected: "one of low, high".into(),
        }));
        assert_eq!(
            error.to_string(),
            "setting `llm.effort` cannot be `max`: it takes one of low, high"
        );
        let error = AwError::Rejected(Rejection::Ambiguous {
            command: "dream".into(),
            hooks: vec!["a".into(), "b".into()],
        });
        assert_eq!(
            error.to_string(),
            "/dream is a command of a and b; type /a:dream or /b:dream"
        );
        let error = AwError::Rejected(Rejection::Recreate {
            hook: hook(),
            reason: FailureReason::MemoryLimit { limit_mb: 64 },
        });
        assert_eq!(
            error.to_string(),
            "hook `model` could not start with its new settings: it exceeded its memory limit of 64 MiB, so it keeps its old ones"
        );
    }

    fn fetch(failure: FetchFailure) -> AwError {
        fetch_from("aw:tools-fs@0.2", failure)
    }

    fn fetch_from(source: &str, failure: FetchFailure) -> AwError {
        AwError::Engine(EngineError::Fetch(Box::new(FetchError {
            hook: Some(hook()),
            source_ref: source.into(),
            registry: "ghcr.io".into(),
            failure,
        })))
    }

    fn metadata_error() -> aw_data::MetadataError {
        match aw_data::ComponentMetadata::parse([b"x".as_slice()]) {
            Err(error) => error,
            Ok(_) => unreachable!("`x` is not JSON"),
        }
    }

    fn wasmtime_error() -> wasmtime::Error {
        wasmtime::Error::msg("wasmtime said no")
    }

    #[test]
    fn every_class_follows_its_codes_hundreds() {
        for (error, _, _, _) in every_error() {
            let expected = match error.code().get(..4) {
                Some("AW02") => ExitClass::Runtime,
                Some("AW03") => ExitClass::Integrity,
                Some("AW04") => ExitClass::NotFound,
                Some("AW06") => ExitClass::Interrupted,
                _ => ExitClass::Usage,
            };
            assert_eq!(error.exit_class(), expected, "{}", error.code());
        }
    }

    #[test]
    fn every_error_has_its_code_class_and_fix() {
        for (error, code, class, fix) in every_error() {
            assert_eq!(error.code(), code, "{error:?}");
            assert_eq!(error.exit_class(), class, "{error:?}");
            let help = error.help().unwrap_or_default();
            assert!(help.contains(fix), "{code}: `{help}` lacks `{fix}`");
            assert!(error.help().is_some() || code == "AW0600", "{code} has no fix");
        }
    }

    #[test]
    fn every_code_is_listed_and_documented() {
        let listed: BTreeSet<_> = ERRORS.iter().map(|doc| doc.code).collect();
        assert_eq!(listed.len(), ERRORS.len(), "codes are unique");
        let used: BTreeSet<_> = every_error().iter().map(|(error, ..)| error.code()).collect();
        assert_eq!(used, listed);
        let docs =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/08-error-reference.md")).unwrap();
        for code in listed {
            assert!(
                docs.contains(&format!("## {code}")),
                "docs/08-error-reference.md lacks {code}"
            );
        }
    }

    #[test]
    fn exit_codes() {
        let codes: Vec<_> = [
            ExitClass::Runtime,
            ExitClass::Usage,
            ExitClass::Integrity,
            ExitClass::NotFound,
            ExitClass::Interrupted,
        ]
        .map(ExitClass::code)
        .to_vec();
        assert_eq!(codes, [1, 2, 3, 4, 130]);
    }

    #[test]
    fn reports_point_at_the_manifest_and_carry_causes() {
        let env = ProcessEnv::new("/home/me/project").with_home_dir("/home/me");
        let report = AwError::Denied(Denial {
            hook: hook(),
            capability: DeniedCapability::Http {
                authority: "api.example.com:443".into(),
            },
        })
        .report(&env);
        assert_eq!(report.code, "AW0213");
        assert_eq!(
            report.message,
            "hook `model` was denied network access to api.example.com:443"
        );
        let pointer = report.location.unwrap();
        assert_eq!((pointer.path.as_str(), pointer.line), ("aw.toml", 3));

        let elsewhere = ProcessEnv::new("/srv").with_home_dir("/home/me");
        let report = AwError::Manifest(ManifestError::Syntax {
            message: "x".into(),
            location: location(),
        })
        .report(&elsewhere);
        assert_eq!(report.location.unwrap().path, "~/project/aw.toml");

        let report = AwError::Manifest(ManifestError::Read {
            path: path(),
            source: io(),
        })
        .report(&env);
        assert_eq!(report.causes, ["permission denied"]);
        let report = failure(FailureReason::Trap {
            detail: "wasm trap: unreachable".into(),
        })
        .report(&env);
        assert_eq!(report.causes, ["wasm trap: unreachable"]);
        let report = fetch(FetchFailure::Unreachable {
            cause: "dns error".into(),
        })
        .report(&env);
        assert_eq!(
            report.message,
            "could not reach ghcr.io to fetch `aw:tools-fs@0.2` for hook `model`"
        );
        assert_eq!(report.location.unwrap().line, 3);
        assert_eq!(report.causes, ["dns error"]);
    }
}
