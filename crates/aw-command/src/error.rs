//! The error taxonomy: every failure a user can see, with its code, exit class,
//! message, location and fix.

use std::io;
use std::path::Path;

use aw_data::{HomeError, LocateError, Location, LockError, ManifestError, ProcessEnv};
use aw_engine::{Denial, DeniedCapability, EngineError, FailureReason, HookFailure, PinnedBy};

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
    /// Loading or running components failed.
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// A hook was denied a capability. The session continued.
    #[error("{0}")]
    Denied(Denial),
    /// The command line is invalid.
    #[error("{message}")]
    Usage {
        /// The parser's description of the problem.
        message: String,
    },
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

/// Every error code, in order, with a one-line summary. `docs/errors.md`
/// documents each.
pub const ERROR_CODES: &[(&str, &str)] = &[
    ("AW0100", "the manifest could not be read"),
    ("AW0101", "the manifest is not valid TOML"),
    ("AW0102", "a manifest field is unknown, missing or of the wrong type"),
    ("AW0103", "unsupported manifest format version"),
    ("AW0104", "two hooks share a name"),
    ("AW0105", "unknown hook kind"),
    ("AW0106", "a hook has no component"),
    ("AW0107", "a hook's source cannot be fetched by this version"),
    ("AW0108", "`uses` names a stack with no hooks"),
    ("AW0109", "invalid hook or stack name"),
    ("AW0110", "invalid permission grant"),
    ("AW0111", "invalid limit"),
    ("AW0112", "no driver hook"),
    ("AW0113", "more than one driver hook"),
    ("AW0114", "a config secret names an unset variable"),
    ("AW0115", "invalid sha256"),
    ("AW0116", "a driver stack was named"),
    ("AW0120", "no manifest found"),
    ("AW0121", "no aw home"),
    ("AW0200", "the WebAssembly engine could not start"),
    ("AW0201", "a hook trapped"),
    ("AW0202", "a hook exceeded its memory limit"),
    ("AW0203", "a hook exceeded its call deadline"),
    ("AW0204", "the driver returned an error"),
    ("AW0205", "a file in the aw home could not be written"),
    ("AW0206", "the lock file could not be read or written"),
    ("AW0207", "a component file could not be read"),
    ("AW0208", "a hook could not be linked"),
    ("AW0209", "a granted directory could not be opened"),
    ("AW0210", "the working directory could not be read"),
    ("AW0211", "aw could not start"),
    ("AW0213", "a hook was denied network access"),
    ("AW0301", "a component does not match the lock file"),
    ("AW0302", "a component does not match its sha256"),
    ("AW0303", "not a WebAssembly component"),
    ("AW0304", "a WASI 0.2 component"),
    ("AW0305", "a component does not export its hook kind"),
    ("AW0306", "a component imports something aw does not provide"),
    ("AW0307", "an invalid component"),
    ("AW0308", "the lock file is invalid"),
    ("AW0401", "the manifest path does not exist"),
    ("AW0402", "no manifest with that name"),
    ("AW0403", "a component file does not exist"),
    ("AW0404", "a granted directory does not exist"),
    ("AW0500", "invalid command line"),
    ("AW0501", "a hook needs a terminal"),
    ("AW0600", "interrupted"),
];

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
    /// A command-line error, from the argument parser's description.
    pub fn usage(message: impl Into<String>) -> Self {
        AwError::Usage {
            message: message.into(),
        }
    }

    /// The stable error code.
    pub fn code(&self) -> &'static str {
        match self {
            AwError::Manifest(error) => match error {
                ManifestError::Read { .. } => "AW0100",
                ManifestError::Syntax { .. } => "AW0101",
                ManifestError::Invalid { .. } => "AW0102",
                ManifestError::UnsupportedVersion { .. } => "AW0103",
                ManifestError::DuplicateName { .. } => "AW0104",
                ManifestError::UnknownKind { .. } => "AW0105",
                ManifestError::MissingSource { .. } => "AW0106",
                ManifestError::UnsupportedSource { .. } => "AW0107",
                ManifestError::UnknownStack { .. } => "AW0108",
                ManifestError::InvalidName { .. } => "AW0109",
                ManifestError::InvalidGrant { .. } => "AW0110",
                ManifestError::InvalidLimit { .. } => "AW0111",
                ManifestError::NoDriver { .. } => "AW0112",
                ManifestError::MultipleDrivers { .. } => "AW0113",
                ManifestError::MissingSecret { .. } => "AW0114",
                ManifestError::InvalidDigest { .. } => "AW0115",
                ManifestError::DriverStack { .. } => "AW0116",
                ManifestError::GrantPathMissing { .. } => "AW0404",
            },
            AwError::Lock(error) => match error {
                LockError::Io { .. } => "AW0206",
                LockError::Invalid { .. } => "AW0308",
            },
            AwError::Home(HomeError::NoHome) => "AW0121",
            AwError::Locate(error) => match error {
                LocateError::NotFound { .. } => "AW0401",
                LocateError::NamedNotFound { .. } => "AW0402",
                LocateError::NoManifest { .. } => "AW0120",
            },
            AwError::Engine(error) => match error {
                EngineError::Runtime(_) => "AW0200",
                EngineError::ComponentNotFound { .. } => "AW0403",
                EngineError::ComponentRead { .. } => "AW0207",
                EngineError::DigestMismatch {
                    pinned_by: PinnedBy::Lock,
                    ..
                } => "AW0301",
                EngineError::DigestMismatch { .. } => "AW0302",
                EngineError::NotAComponent { .. } => "AW0303",
                EngineError::Wasi02 { .. } => "AW0304",
                EngineError::MissingExport { .. } => "AW0305",
                EngineError::UnsupportedImport { .. } => "AW0306",
                EngineError::InvalidComponent { .. } => "AW0307",
                EngineError::Link { .. } => "AW0208",
                EngineError::Preopen { .. } => "AW0209",
                EngineError::Write { .. } => "AW0205",
                EngineError::HookFailed(failure) => match failure.reason {
                    FailureReason::Trap { .. } => "AW0201",
                    FailureReason::MemoryLimit { .. } => "AW0202",
                    FailureReason::Deadline { .. } => "AW0203",
                },
                EngineError::DriverFailed { .. } => "AW0204",
                EngineError::NeedsTerminal { .. } => "AW0501",
            },
            AwError::Denied(denial) => match denial.capability {
                DeniedCapability::Http { .. } => "AW0213",
            },
            AwError::Usage { .. } => "AW0500",
            AwError::CurrentDir(_) => "AW0210",
            AwError::Startup(_) => "AW0211",
            AwError::Interrupted => "AW0600",
        }
    }

    /// The exit class, from the code's hundreds: `01xx` configuration,
    /// `02xx` runtime, `03xx` integrity, `04xx` not found, `05xx` usage.
    pub fn exit_class(&self) -> ExitClass {
        match self {
            AwError::Interrupted => ExitClass::Interrupted,
            AwError::Manifest(ManifestError::GrantPathMissing { .. })
            | AwError::Locate(LocateError::NotFound { .. } | LocateError::NamedNotFound { .. })
            | AwError::Engine(EngineError::ComponentNotFound { .. }) => ExitClass::NotFound,
            AwError::Manifest(_)
            | AwError::Home(_)
            | AwError::Locate(LocateError::NoManifest { .. })
            | AwError::Engine(EngineError::NeedsTerminal { .. })
            | AwError::Usage { .. } => ExitClass::Usage,
            AwError::Lock(LockError::Invalid { .. })
            | AwError::Engine(
                EngineError::DigestMismatch { .. }
                | EngineError::NotAComponent { .. }
                | EngineError::Wasi02 { .. }
                | EngineError::MissingExport { .. }
                | EngineError::UnsupportedImport { .. }
                | EngineError::InvalidComponent { .. },
            ) => ExitClass::Integrity,
            AwError::Lock(LockError::Io { .. })
            | AwError::Engine(
                EngineError::Runtime(_)
                | EngineError::ComponentRead { .. }
                | EngineError::Link { .. }
                | EngineError::Preopen { .. }
                | EngineError::Write { .. }
                | EngineError::HookFailed(_)
                | EngineError::DriverFailed { .. },
            )
            | AwError::Denied(_)
            | AwError::CurrentDir(_)
            | AwError::Startup(_) => ExitClass::Runtime,
        }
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
            AwError::Denied(denial) => match &denial.capability {
                DeniedCapability::Http { authority } => {
                    format!("grant it in the hook's permissions:\npermissions = {{ http = [\"{authority}\"] }}")
                }
            },
            AwError::Usage { .. } => "run `aw --help` to see the commands and flags".to_string(),
            AwError::CurrentDir(_) => "run aw from a directory that exists and you can read".to_string(),
            AwError::Startup(_) => "run with -v to see why; check the process's resource limits".to_string(),
            AwError::Interrupted => return None,
        };
        Some(help)
    }

    /// The manifest or lock location the error points at.
    pub fn location(&self) -> Option<&Location> {
        match self {
            AwError::Manifest(error) => error.location(),
            AwError::Lock(LockError::Invalid { location, .. }) => Some(location),
            AwError::Engine(error) => engine_hook(error).and_then(|hook| hook.location.as_deref()),
            AwError::Denied(denial) => denial.hook.location.as_deref(),
            AwError::Lock(LockError::Io { .. })
            | AwError::Home(_)
            | AwError::Locate(_)
            | AwError::Usage { .. }
            | AwError::CurrentDir(_)
            | AwError::Startup(_)
            | AwError::Interrupted => None,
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
        if let AwError::Engine(EngineError::HookFailed(HookFailure {
            reason: FailureReason::Trap { detail },
            ..
        })) = self
        {
            causes.push(detail.clone());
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
    if let Ok(relative) = path.strip_prefix(env.cwd()) {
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

const KINDS: &str = "driver, input, context, model, tools, gate, prompt, output, lifecycle";

fn manifest_help(error: &ManifestError) -> String {
    match error {
        ManifestError::Read { path, .. } => format!("check that {} is a readable file", path.display()),
        ManifestError::Syntax { .. } => "fix the TOML syntax at the marked position".to_string(),
        ManifestError::Invalid { .. } => "see docs/manifest.md for the fields a manifest accepts".to_string(),
        ManifestError::UnsupportedVersion { .. } => "set `manifest = 1` in the [aw] table".to_string(),
        ManifestError::DuplicateName { .. } => "give each [[hook]] a unique `name`".to_string(),
        ManifestError::UnknownKind { .. } => format!("use one of: {KINDS}"),
        ManifestError::MissingSource { .. } => "add the component file to the hook:\npath = \"hook.wasm\"".to_string(),
        ManifestError::UnsupportedSource { .. } => {
            "build the component locally and point `path` at the .wasm file".to_string()
        }
        ManifestError::UnknownStack { kind, stack, .. } => {
            format!("add a {kind} hook with `stack = \"{stack}\"`, or remove `{kind}` from `uses`")
        }
        ManifestError::InvalidName { .. } => "rename it, for example `my-hook`".to_string(),
        ManifestError::InvalidGrant { .. } => "grants look like:\npermissions = { fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"ro\" }], http = [\"api.example.com:443\"], env = [\"NAME\"] }".to_string(),
        ManifestError::InvalidLimit { .. } => {
            "use `memory_mb` from 1 to 4096 and `call_timeout_ms` from 1 to 3600000".to_string()
        }
        ManifestError::NoDriver { .. } => "add a hook that runs the agent loop:\nkind = \"driver\"".to_string(),
        ManifestError::MultipleDrivers { second, .. } => format!("remove `{second}` or change its kind"),
        ManifestError::MissingSecret { var, .. } => format!("set it before running aw:\nexport {var}=…"),
        ManifestError::InvalidDigest { .. } => {
            "use the component's SHA-256 as 64 lowercase hex digits, as `sha256sum` prints it".to_string()
        }
        ManifestError::DriverStack { .. } => "remove `driver` from `uses`".to_string(),
        ManifestError::GrantPathMissing { .. } => "create the directory, or fix `host` in the grant".to_string(),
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

fn engine_hook(error: &EngineError) -> Option<&aw_engine::HookRef> {
    match error {
        EngineError::ComponentNotFound { hook, .. }
        | EngineError::ComponentRead { hook, .. }
        | EngineError::DigestMismatch { hook, .. }
        | EngineError::NotAComponent { hook, .. }
        | EngineError::Wasi02 { hook, .. }
        | EngineError::InvalidComponent { hook, .. }
        | EngineError::MissingExport { hook, .. }
        | EngineError::UnsupportedImport { hook, .. }
        | EngineError::Link { hook, .. }
        | EngineError::Preopen { hook, .. }
        | EngineError::DriverFailed { hook, .. }
        | EngineError::NeedsTerminal { hook } => Some(hook),
        EngineError::HookFailed(failure) => Some(&failure.hook),
        EngineError::Runtime(_) | EngineError::Write { .. } => None,
    }
}

fn engine_help(error: &EngineError) -> Option<String> {
    let help = match error {
        EngineError::Runtime(_) => return None,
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
        } => format!("if the component changed on purpose, update the manifest:\nsha256 = \"{actual}\""),
        EngineError::DigestMismatch {
            pinned_by: PinnedBy::Release,
            ..
        } => "reinstall aw: its default components must not be modified".to_string(),
        EngineError::NotAComponent { .. } => {
            "build it as a WASI 0.3 component for the wasm32-wasip3 target".to_string()
        }
        EngineError::Wasi02 { .. } => "rebuild it for the wasm32-wasip3 target".to_string(),
        EngineError::MissingExport { .. } => {
            "check the hook's `kind`, or rebuild the component for that kind".to_string()
        }
        EngineError::UnsupportedImport { .. } => "rebuild it against the WIT worlds in aw:hooks@0.1.0".to_string(),
        EngineError::InvalidComponent { .. } => {
            "rebuild the component: the file may be truncated or corrupt".to_string()
        }
        EngineError::Link { .. } => "rebuild the component against aw:hooks@0.1.0".to_string(),
        EngineError::Preopen { path, .. } => format!("check that {} is readable", path.display()),
        EngineError::Write { path, .. } => {
            format!("check that {} is writable, or move it with a path flag", dir_of(path))
        }
        EngineError::HookFailed(failure) => match failure.reason {
            FailureReason::MemoryLimit { limit_mb } => format!(
                "raise the hook's memory cap:\nlimits = {{ memory_mb = {} }}",
                limit_mb.saturating_mul(2).min(4096)
            ),
            FailureReason::Deadline { limit_ms } => format!(
                "raise the hook's deadline:\nlimits = {{ call_timeout_ms = {} }}",
                limit_ms.saturating_mul(2).min(3_600_000)
            ),
            FailureReason::Trap { .. } => "this is a bug in the component; run with -v to see the trap".to_string(),
        },
        EngineError::DriverFailed { .. } => "check the hooks the driver calls, or the session log".to_string(),
        EngineError::NeedsTerminal { .. } => {
            "run aw in a terminal, or give the hook's answers another way, such as a gate that allows the tools you trust"
                .to_string()
        }
    };
    Some(help)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use aw_data::{Digest, HookKind};
    use aw_engine::HookRef;

    use super::*;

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
                "docs/manifest.md",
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
                m(ManifestError::UnsupportedSource {
                    hook: "a".into(),
                    source_ref: "oci://x".into(),
                    location: location(),
                }),
                "AW0107",
                Usage,
                "`path`",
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
                    location: location(),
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
                AwError::Locate(LocateError::NoManifest { searched: vec![] }),
                "AW0120",
                Usage,
                "-m <path>",
            ),
            (AwError::Home(HomeError::NoHome), "AW0121", Usage, "AW_HOME"),
            (AwError::CurrentDir(io()), "AW0210", Runtime, "directory"),
            (AwError::Startup(io()), "AW0211", Runtime, "resource limits"),
            (e(EngineError::Runtime(wasmtime_error())), "AW0200", Runtime, ""),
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
                AwError::Lock(LockError::Io {
                    action: "write",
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
                "aw:hooks@0.1.0",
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
                "sha256 = ",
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
                "wasm32-wasip3",
            ),
            (
                e(EngineError::MissingExport {
                    hook: hook(),
                    kind: HookKind::Model,
                    interface: "aw:hooks/model@0.1.0".into(),
                }),
                "AW0305",
                Integrity,
                "`kind`",
            ),
            (
                e(EngineError::UnsupportedImport {
                    hook: hook(),
                    import: "x:y/z".into(),
                }),
                "AW0306",
                Integrity,
                "aw:hooks@0.1.0",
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
            (AwError::usage("unexpected argument"), "AW0500", Usage, "aw --help"),
            (
                e(EngineError::NeedsTerminal { hook: hook() }),
                "AW0501",
                Usage,
                "in a terminal",
            ),
            (AwError::Interrupted, "AW0600", Interrupted, ""),
        ]
    }

    fn wasmtime_error() -> wasmtime::Error {
        wasmtime::Error::msg("wasmtime said no")
    }

    #[test]
    fn every_error_has_its_code_class_and_fix() {
        for (error, code, class, fix) in every_error() {
            assert_eq!(error.code(), code, "{error:?}");
            assert_eq!(error.exit_class(), class, "{error:?}");
            let help = error.help().unwrap_or_default();
            assert!(help.contains(fix), "{code}: `{help}` lacks `{fix}`");
            assert!(
                error.help().is_some() || matches!(code, "AW0200" | "AW0600"),
                "{code} has no fix"
            );
        }
    }

    #[test]
    fn every_code_is_listed_and_documented() {
        let listed: BTreeSet<_> = ERROR_CODES.iter().map(|(code, _)| *code).collect();
        assert_eq!(listed.len(), ERROR_CODES.len(), "codes are unique");
        let used: BTreeSet<_> = every_error().iter().map(|(error, ..)| error.code()).collect();
        assert_eq!(used, listed);
        let docs = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/errors.md")).unwrap();
        for code in listed {
            assert!(docs.contains(&format!("## {code}")), "docs/errors.md lacks {code}");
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
    }
}
