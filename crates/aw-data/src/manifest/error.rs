use std::io;
use std::path::PathBuf;

use crate::manifest::HookKind;
use crate::source::Location;

/// A manifest could not be read, parsed or resolved.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The manifest file could not be read.
    #[error("could not read manifest {}", path.display())]
    Read {
        /// The manifest.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// The manifest is not valid TOML.
    #[error("{message}")]
    Syntax {
        /// The parser's description.
        message: String,
        /// Where parsing failed.
        location: Location,
    },
    /// A field is unknown, missing or of the wrong type.
    #[error("{message}")]
    Invalid {
        /// What is wrong.
        message: String,
        /// The offending field.
        location: Location,
    },
    /// `[aw] manifest` names a format version this aw cannot read.
    #[error("manifest format version {found} is not supported; this aw reads version 1")]
    UnsupportedVersion {
        /// The version found.
        found: i64,
        /// The `manifest` field.
        location: Location,
    },
    /// `kind` names no hook kind.
    #[error("unknown hook kind `{kind}`")]
    UnknownKind {
        /// The kind as written.
        kind: String,
        /// The `kind` field.
        location: Location,
    },
    /// A hook or stack name has characters aw does not allow.
    #[error("invalid name `{name}`: use lowercase letters, digits, `-` and `_`, starting with a letter or digit")]
    InvalidName {
        /// The name as written.
        name: String,
        /// The name.
        location: Location,
    },
    /// Two hooks share a name.
    #[error("more than one hook is named `{name}`")]
    DuplicateName {
        /// The shared name.
        name: String,
        /// The second hook.
        location: Location,
    },
    /// A hook has no component source.
    #[error("hook `{hook}` has no component")]
    MissingSource {
        /// The hook.
        hook: String,
        /// The hook entry.
        location: Location,
    },
    /// A hook's source cannot be fetched by this version of aw.
    #[error("hook `{hook}` uses source `{source_ref}`, which this version of aw cannot fetch")]
    UnsupportedSource {
        /// The hook.
        hook: String,
        /// The source as written.
        source_ref: String,
        /// The `source` field.
        location: Location,
    },
    /// `sha256` is not a SHA-256 digest.
    #[error("hook `{hook}` has an invalid sha256: expected 64 lowercase hex digits")]
    InvalidDigest {
        /// The hook.
        hook: String,
        /// The `sha256` field.
        location: Location,
    },
    /// A permission grant is malformed.
    #[error("hook `{hook}` has an invalid permission: {message}")]
    InvalidGrant {
        /// The hook.
        hook: String,
        /// What is wrong.
        message: String,
        /// The grant.
        location: Location,
    },
    /// A filesystem grant names a host directory that does not exist.
    #[error("hook `{hook}` is granted {}, which does not exist", path.display())]
    GrantPathMissing {
        /// The hook.
        hook: String,
        /// The host directory.
        path: PathBuf,
        /// The grant.
        location: Location,
    },
    /// A limit is out of range.
    #[error("hook `{hook}` has an invalid limit: {message}")]
    InvalidLimit {
        /// The hook.
        hook: String,
        /// What is wrong.
        message: String,
        /// The limit.
        location: Location,
    },
    /// `uses` names a stack that has no hooks.
    #[error("hook `{hook}` uses {kind} stack `{stack}`, but no {kind} hook is in that stack")]
    UnknownStack {
        /// The hook.
        hook: String,
        /// The kind of the stack.
        kind: HookKind,
        /// The stack name.
        stack: String,
        /// The `uses` field.
        location: Location,
    },
    /// `uses` binds the driver kind, which has no stacks.
    #[error("hook `{hook}` cannot use a driver stack: a session has one driver")]
    DriverStack {
        /// The hook.
        hook: String,
        /// The `uses` or `stack` field.
        location: Location,
    },
    /// No hook is a driver.
    #[error("{} has no driver hook", path.display())]
    NoDriver {
        /// The manifest.
        path: PathBuf,
    },
    /// More than one hook is a driver.
    #[error("hooks `{first}` and `{second}` are both drivers; a session has one driver")]
    MultipleDrivers {
        /// The first driver.
        first: String,
        /// The second driver.
        second: String,
        /// The second driver's entry, when it is in the manifest.
        location: Option<Location>,
    },
    /// A `{ env = "NAME" }` config value names an unset variable.
    #[error("hook `{hook}` reads its config from {var}, which is not set")]
    MissingSecret {
        /// The hook.
        hook: String,
        /// The environment variable.
        var: String,
        /// The `config` field.
        location: Location,
    },
}

impl ManifestError {
    /// Where in the manifest the error is, when it is in one place.
    pub fn location(&self) -> Option<&Location> {
        match self {
            ManifestError::Read { .. } | ManifestError::NoDriver { .. } => None,
            ManifestError::MultipleDrivers { location, .. } => location.as_ref(),
            ManifestError::Syntax { location, .. }
            | ManifestError::Invalid { location, .. }
            | ManifestError::UnsupportedVersion { location, .. }
            | ManifestError::UnknownKind { location, .. }
            | ManifestError::InvalidName { location, .. }
            | ManifestError::DuplicateName { location, .. }
            | ManifestError::MissingSource { location, .. }
            | ManifestError::UnsupportedSource { location, .. }
            | ManifestError::InvalidDigest { location, .. }
            | ManifestError::InvalidGrant { location, .. }
            | ManifestError::GrantPathMissing { location, .. }
            | ManifestError::InvalidLimit { location, .. }
            | ManifestError::UnknownStack { location, .. }
            | ManifestError::DriverStack { location, .. }
            | ManifestError::MissingSecret { location, .. } => Some(location),
        }
    }
}
