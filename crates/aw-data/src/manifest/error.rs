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
    /// `[aw] requires` names aw versions this aw is not.
    #[error("the manifest needs aw {requires}, and this is aw {}", crate::AW_VERSION)]
    NeedsNewerAw {
        /// The requirement as written.
        requires: String,
        /// The `requires` field.
        location: Location,
    },
    /// A hook name uses `:`, which is reserved for hooks from plugins.
    #[error("hook name `{name}` uses `:`, which is reserved for hooks from plugins")]
    ReservedName {
        /// The name as written.
        name: String,
        /// The name.
        location: Location,
    },
    /// A hook is named like a hook of a layer below without `replace`.
    #[error("hook `{name}` is already {below}")]
    NameTaken {
        /// The shared name.
        name: String,
        /// The hook below, described: `a default hook`.
        below: String,
        /// The entry's name, when it is in a file.
        location: Option<Location>,
    },
    /// `replace` or `remove` names a hook no layer below has.
    #[error("`{field}` names hook `{name}`, but no layer below this manifest has a hook of that name")]
    NotBelow {
        /// The name.
        name: String,
        /// `replace` or `remove`.
        field: &'static str,
        /// The hooks the layers below have, in stack order.
        known: Vec<String>,
        /// Where the name is written, when it is in a file. Boxed to keep
        /// the error small.
        location: Option<Box<Location>>,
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
    /// A hook's `source` is not a component reference.
    #[error("hook `{hook}` has an invalid source: {message}")]
    InvalidSource {
        /// The hook.
        hook: String,
        /// What is wrong.
        message: String,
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
    /// A filesystem grant's host path holds a placeholder aw does not know.
    #[error("hook `{hook}` is granted a path with the unknown placeholder {placeholder}")]
    UnknownPlaceholder {
        /// The hook.
        hook: String,
        /// The placeholder, with its braces.
        placeholder: String,
        /// The grant.
        location: Location,
    },
    /// An `http` grant has a wildcard where none may be, or is `*:*`.
    #[error("hook `{hook}` has an invalid http pattern `{grant}`: {reason}")]
    InvalidHttpPattern {
        /// The hook.
        hook: Box<str>,
        /// The grant as written.
        grant: Box<str>,
        /// What is wrong.
        reason: Box<str>,
        /// The grant.
        location: Location,
    },
    /// A `schemes` grant is not `http`, the only scheme to grant; the fix
    /// is [`super::scheme_fix`].
    #[error(
        "`{hook}` is granted the scheme `{scheme}`: the only scheme to grant is `http`; `https` is always allowed; `file:` URLs are governed by `fs`; `data:` URLs need no grant"
    )]
    InvalidScheme {
        /// The hook, or the plugin whose `permissions` grant the scheme.
        hook: String,
        /// The scheme as written.
        scheme: String,
        /// The grant.
        location: Location,
    },
    /// A filesystem grant names `{home}`, and the user has no home
    /// directory.
    #[error("hook `{hook}` is granted a path under {{home}}, and there is no home directory")]
    NoHomeForGrant {
        /// The hook.
        hook: String,
        /// The grant.
        location: Location,
    },
    /// A plugin's `process` grant `./x` does not resolve to a program inside
    /// the plugin.
    #[error("plugin `{plugin}` grants `{program}`, which is not a program inside the plugin's directory")]
    PluginProgramOutside {
        /// The plugin.
        plugin: String,
        /// The grant as written.
        program: String,
        /// The `[[plugin]]` entry.
        location: Location,
    },
    /// A `[[plugin]]` entry has both `path` and `name`, or neither.
    #[error("a `[[plugin]]` entry needs exactly one of `path` and `name`")]
    PluginSource {
        /// The entry.
        location: Location,
    },
    /// `hooks.<name>` of a `[[plugin]]` entry names no hook the plugin ships.
    #[error("plugin `{plugin}` ships no aw hook `{hook}`")]
    UnknownPluginHook {
        /// The plugin.
        plugin: Box<str>,
        /// The name in `hooks.<name>`.
        hook: Box<str>,
        /// The hooks it ships.
        ships: Box<[String]>,
        /// `hooks.<name>`.
        location: Location,
    },
    /// A plugin's `mcp.json` is invalid; its MCP servers are left out. A
    /// warning.
    #[error("plugin `{plugin}`'s mcp.json is left out: {message}")]
    PluginMcpInvalid {
        /// The plugin.
        plugin: String,
        /// What is wrong.
        message: String,
        /// Where in `mcp.json`.
        location: Location,
    },
    /// One of a plugin's aw hook entries is invalid; the hook is left out.
    /// A warning.
    #[error("plugin `{plugin}`'s aw hook {hook} is left out: {message}")]
    PluginHookInvalid {
        /// The plugin.
        plugin: Box<str>,
        /// The hook's name, quoted, or its place in the list.
        hook: Box<str>,
        /// What is wrong.
        message: Box<str>,
        /// The plugin's `plugin.json`.
        location: Location,
    },
    /// A plugin's `plugin.json` is invalid, so the plugin is rejected.
    #[error("plugin `{plugin}` is invalid: {message}")]
    InvalidPlugin {
        /// The plugin, as the manifest names it.
        plugin: String,
        /// What is wrong.
        message: String,
        /// Where in `plugin.json`, or the `[[plugin]]` entry.
        location: Location,
    },
    /// A plugin has parts aw does not read. A warning.
    #[error("plugin `{plugin}`: {message}")]
    PluginIgnored {
        /// The plugin.
        plugin: String,
        /// What is ignored.
        message: String,
        /// The `[[plugin]]` entry.
        location: Location,
    },
    /// A plugin's files no longer match the digest the lock pins.
    #[error("plugin `{plugin}` changed since it was pinned in the lock file")]
    PluginChanged {
        /// The plugin.
        plugin: String,
        /// The `[[plugin]]` entry.
        location: Location,
    },
    /// A `[[plugin]]` entry names a directory that does not exist.
    #[error("plugin directory {} does not exist", path.display())]
    PluginMissing {
        /// The directory.
        path: PathBuf,
        /// The entry.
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
    /// A filesystem grant without `guest` names a host directory whose path
    /// cannot also be the path the hook sees.
    #[error(
        "hook `{hook}` is granted {} without a `guest` path, and the hook cannot see it at the same path: {}",
        path.display(),
        not_a_guest_path(path)
    )]
    GrantGuestPath {
        /// The host directory, resolved: not UTF-8, or not starting with
        /// `/`.
        path: PathBuf,
        /// The hook.
        hook: String,
        /// The grant.
        location: Location,
    },
    /// A path given with `--add-dir` is not a directory, or no longer the
    /// one it was when it was given.
    #[error("--add-dir {} is not a directory that exists", AddedPath(path))]
    AddedDirMissing {
        /// The path as given, or the directory it was.
        path: PathBuf,
    },
    /// A directory given with `--add-dir` has a path no hook can see it at.
    #[error(
        "no hook can see --add-dir {} at its own path: {}",
        AddedPath(path),
        not_a_guest_path(path)
    )]
    AddedDirPath {
        /// The directory, resolved: not UTF-8, or not starting with `/`.
        path: PathBuf,
    },
    /// Two filesystem grants of one hook map to the same guest path.
    #[error("hook `{hook}` is granted two directories at the guest path {guest}")]
    DuplicateGuestPath {
        /// The hook.
        hook: String,
        /// The guest path both grants map to.
        guest: String,
        /// The second grant.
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
    /// A hook's config does not match the keys its component declares, or
    /// holds a secret reference that is malformed or where the component
    /// takes none.
    #[error("{}", problem.sentence(hook, path))]
    InvalidConfig {
        /// The hook.
        hook: String,
        /// Where the value is in the config; depth 1 for a top-level key.
        path: crate::config::ConfigPath,
        /// What is wrong with it.
        problem: Box<crate::config_keys::ConfigProblem>,
        /// The offending key or value, else the hook's `config`, when it
        /// is in the manifest.
        location: Option<Box<Location>>,
    },
    /// A secret reference's `format` is invalid. Checked before the
    /// variable is read.
    #[error("hook `{hook}`'s config `{path}` has an invalid format: {}", problem.reason())]
    InvalidSecretFormat {
        /// The hook.
        hook: String,
        /// Where the reference is in the config.
        path: crate::config::ConfigPath,
        /// What is wrong with it.
        problem: crate::config::FormatProblem,
        /// The `format` value, when it is in the manifest.
        location: Option<Box<Location>>,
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
    /// `settings.<key>` names a setting the hook's component does not
    /// declare.
    #[error("hook `{hook}` has no setting `{key}`")]
    UnknownSetting {
        /// The hook.
        hook: String,
        /// The key as written.
        key: String,
        /// The settings its component declares.
        declared: Vec<String>,
        /// The `settings` entry.
        location: Box<Location>,
    },
    /// `settings.<key>` lets a setting do what its component does not
    /// allow.
    #[error("hook `{hook}`'s setting `{key}` cannot {what}")]
    SettingWidened {
        /// The hook.
        hook: String,
        /// The key.
        key: String,
        /// What it may not do.
        what: String,
        /// The `settings` entry.
        location: Box<Location>,
    },
    /// Two hooks claim one flag or command name and no alias picks one.
    #[error("{kind} `{name}` is claimed by both {first} and {second}")]
    SettingCollision {
        /// `flag` or `command`.
        kind: &'static str,
        /// The shared name.
        name: String,
        /// The first claim, described.
        first: String,
        /// The second claim, described.
        second: String,
        /// What an alias could name to pick the second, as `hook.key`.
        target: Box<str>,
        /// The second claimant's entry, when it is in the manifest.
        location: Option<Box<Location>>,
    },
    /// A setting or alias takes a flag or command the host keeps.
    #[error("{owner} takes {kind} `{name}`, which is aw's own")]
    ShadowsBuiltin {
        /// `flag` or `command`.
        kind: &'static str,
        /// The name.
        name: String,
        /// Who takes it, described.
        owner: String,
        /// Where, when it is in the manifest.
        location: Option<Box<Location>>,
    },
    /// An `[aw.aliases]` entry names nothing it can reach.
    #[error("alias `{name}` is invalid: {reason}")]
    InvalidAlias {
        /// The alias.
        name: String,
        /// What is wrong.
        reason: String,
        /// The entry.
        location: Location,
    },
    /// An `[aw.terminal]` value aw does not take.
    #[error("[aw.terminal] {message}")]
    InvalidTerminal {
        /// What is wrong.
        message: String,
        /// The value.
        location: Location,
    },
    /// A secret reference in a hook's config names an unset variable.
    #[error("hook `{hook}` reads its config from {var}, which is not set")]
    MissingSecret {
        /// The hook.
        hook: String,
        /// The environment variable.
        var: String,
        /// Where the reference is in the config.
        path: crate::config::ConfigPath,
        /// The reference, else the `config` field.
        location: Box<Location>,
    },
    /// A manifest edit names a hook the manifest file has no entry for.
    #[error("{edit} names hook `{hook}`, {}", if *below { "which comes from aw's defaults, not the manifest file" } else { "which the manifest file does not have" })]
    NotInFile {
        /// The edit: `set-config`.
        edit: &'static str,
        /// The hook named.
        hook: String,
        /// Whether a layer below the file has the hook.
        below: bool,
        /// The hooks the file has, in file order.
        known: Vec<String>,
    },
}

/// A path as given to `--add-dir`, with an empty one still to be seen.
struct AddedPath<'a>(&'a std::path::Path);

impl std::fmt::Display for AddedPath<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.as_os_str().is_empty() {
            return f.write_str("\"\"");
        }
        write!(f, "{}", self.0.display())
    }
}

/// Why `path` cannot be the path a hook sees a directory at.
fn not_a_guest_path(path: &std::path::Path) -> &'static str {
    if path.to_str().is_some() {
        "it does not start with `/`"
    } else {
        "its path is not UTF-8"
    }
}

impl ManifestError {
    /// Where in the manifest the error is, when it is in one place.
    pub fn location(&self) -> Option<&Location> {
        match self {
            ManifestError::Read { .. }
            | ManifestError::NoDriver { .. }
            | ManifestError::NotInFile { .. }
            | ManifestError::AddedDirMissing { .. }
            | ManifestError::AddedDirPath { .. } => None,
            ManifestError::MultipleDrivers { location, .. } | ManifestError::NameTaken { location, .. } => {
                location.as_ref()
            }
            ManifestError::NotBelow { location, .. } => location.as_deref(),
            ManifestError::InvalidConfig { location, .. } | ManifestError::InvalidSecretFormat { location, .. } => {
                location.as_deref()
            }
            ManifestError::SettingCollision { location, .. } | ManifestError::ShadowsBuiltin { location, .. } => {
                location.as_deref()
            }
            ManifestError::UnknownSetting { location, .. }
            | ManifestError::SettingWidened { location, .. }
            | ManifestError::MissingSecret { location, .. } => Some(location),
            ManifestError::Syntax { location, .. }
            | ManifestError::Invalid { location, .. }
            | ManifestError::UnsupportedVersion { location, .. }
            | ManifestError::NeedsNewerAw { location, .. }
            | ManifestError::ReservedName { location, .. }
            | ManifestError::UnknownKind { location, .. }
            | ManifestError::InvalidName { location, .. }
            | ManifestError::DuplicateName { location, .. }
            | ManifestError::MissingSource { location, .. }
            | ManifestError::InvalidSource { location, .. }
            | ManifestError::InvalidDigest { location, .. }
            | ManifestError::InvalidGrant { location, .. }
            | ManifestError::GrantPathMissing { location, .. }
            | ManifestError::UnknownPlaceholder { location, .. }
            | ManifestError::InvalidHttpPattern { location, .. }
            | ManifestError::InvalidScheme { location, .. }
            | ManifestError::NoHomeForGrant { location, .. }
            | ManifestError::GrantGuestPath { location, .. }
            | ManifestError::DuplicateGuestPath { location, .. }
            | ManifestError::InvalidLimit { location, .. }
            | ManifestError::UnknownStack { location, .. }
            | ManifestError::DriverStack { location, .. }
            | ManifestError::InvalidAlias { location, .. }
            | ManifestError::InvalidTerminal { location, .. }
            | ManifestError::PluginProgramOutside { location, .. }
            | ManifestError::PluginSource { location }
            | ManifestError::UnknownPluginHook { location, .. }
            | ManifestError::PluginMcpInvalid { location, .. }
            | ManifestError::PluginHookInvalid { location, .. }
            | ManifestError::InvalidPlugin { location, .. }
            | ManifestError::PluginIgnored { location, .. }
            | ManifestError::PluginChanged { location, .. }
            | ManifestError::PluginMissing { location, .. } => Some(location),
        }
    }
}
