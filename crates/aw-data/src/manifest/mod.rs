//! The `aw.toml` manifest: its model, parser and validation.

mod classify;
mod edit;
mod error;
mod fork;
mod history;
mod kind;
mod parse;
mod reference;
mod terminal;
mod write;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub use classify::{Change, Class, Classification, HookDelta, HookKinds, classify, unified_diff};
pub use edit::{Edit, Edited, Position, edit};
pub use error::ManifestError;
pub use fork::{fork_name, rebase_paths, rebase_pins, set_forked_from};
pub use history::{Backup, HISTORY_DIR, ManifestHistory, ManifestLock};
pub use kind::{HookKind, UnknownKind};
pub use reference::{HookReference, ManifestKey, reference};
pub use terminal::{
    InvalidProgramStatus, MAX_TITLE, OscMode, ProgramStatusMode, TITLE_PLACEHOLDERS, TerminalSettings, TitleTemplate,
};
pub use write::{NEW_MANIFEST_HEADER, NewHook, REQUESTED_FS_HOST};

use crate::digest::Digest;
use crate::oci::{InvalidReference, OciReference};
use crate::source::{Location, SourceFile};

/// A parsed and validated manifest, before defaults and the environment are
/// applied (see [`crate::ResolvedManifest`]).
#[derive(Debug, Clone)]
pub struct Manifest {
    file: SourceFile,
    /// The manifest this one was forked from (`[aw] forked_from`), written
    /// by `aw --fork`. Information only: aw never opens it.
    pub forked_from: Option<PathBuf>,
    /// Whether the release's default hooks are merged in (`[aw] defaults`).
    pub defaults: bool,
    /// The aw versions the manifest needs (`[aw] requires`), already
    /// checked against this aw.
    pub requires: Option<String>,
    /// Hooks of the layers below that the manifest removes (`[aw] remove`).
    pub remove: Vec<Removal>,
    /// Logging settings (`[aw] log`).
    pub log: LogSettings,
    /// Role directories the manifest moves (`[aw.paths]`).
    pub paths: ManifestPaths,
    /// How aw reports its state to the terminal (`[aw.terminal]`).
    pub terminal: TerminalSettings,
    /// The hooks, in file order.
    pub hooks: Vec<HookEntry>,
    /// The Agent Plugins the manifest loads (`[[plugin]]`), in file order.
    pub plugins: Vec<PluginEntry>,
    /// Names given to settings and commands that more than one hook claims
    /// (`[aw.aliases]`), in name order.
    pub aliases: Vec<Alias>,
}

/// One `[aw.aliases]` entry: a flag or command name and the setting or
/// hook command it reaches. Two are equal when they are the same alias,
/// wherever each is written.
#[derive(Debug, Clone)]
pub struct Alias {
    /// The flag or command name, without `--` or `/`.
    pub name: String,
    /// What it reaches.
    pub target: AliasTarget,
    /// Where it is written.
    pub location: Location,
}

impl PartialEq for Alias {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.target == other.target
    }
}

impl Eq for Alias {}

/// What an alias reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasTarget {
    /// A setting, written `hook.key`: its flag and its command.
    Setting {
        /// The hook.
        hook: String,
        /// The setting's key.
        key: String,
    },
    /// A command a hook offers, written `hook:command`.
    Command {
        /// The hook.
        hook: String,
        /// The command's name.
        command: String,
    },
}

/// How the manifest exposes one of a hook's settings
/// (`settings.<key> = { flag = false, runtime = false, command = "e" }`).
/// It may hide, rename or lock what the component declares, never let a
/// setting change at run time that the component does not allow. Two are
/// equal when they say the same, wherever each is written.
#[derive(Debug, Clone)]
pub struct SettingOverride {
    /// The flag: hidden, the declared one, or renamed.
    pub flag: Option<Exposure>,
    /// `runtime = false` locks the setting for the session.
    pub runtime: Option<bool>,
    /// The command: hidden, the declared one, or renamed.
    pub command: Option<Exposure>,
    /// Where it is written.
    pub location: Location,
}

impl PartialEq for SettingOverride {
    fn eq(&self, other: &Self) -> bool {
        self.flag == other.flag && self.runtime == other.runtime && self.command == other.command
    }
}

impl Eq for SettingOverride {}

/// Whether a setting has a flag or command, and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exposure {
    /// `false`: none.
    Hidden,
    /// `true`: the one the component declares, else one named after the
    /// key.
    Shown,
    /// This name.
    Named(String),
}

impl Manifest {
    /// Reads and parses the manifest at `path`.
    pub fn load(path: &Path) -> Result<Self, ManifestError> {
        let text = std::fs::read_to_string(path).map_err(|source| ManifestError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(SourceFile::new(path, text))
    }

    /// Parses manifest text. Relative paths in it resolve against the
    /// directory of `file`'s path.
    pub fn parse(file: SourceFile) -> Result<Self, ManifestError> {
        parse::parse(file)
    }

    /// The manifest file.
    pub fn file(&self) -> &SourceFile {
        &self.file
    }

    /// The manifest's path.
    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// The directory relative paths resolve against.
    pub fn dir(&self) -> &Path {
        self.path().parent().unwrap_or(Path::new("."))
    }
}

/// A hook a layer removes from the layers below it, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// The hook's name.
    pub name: String,
    /// Where the name is written.
    pub location: Location,
}

/// One `[[hook]]` entry.
#[derive(Debug, Clone)]
pub struct HookEntry {
    /// Unique name. A name the layers below already use is an error unless
    /// `replace` is set; see [`crate::layers`].
    pub name: String,
    /// Whether the entry replaces the hook of the same name in a layer
    /// below, in its place (`replace = true`).
    pub replace: bool,
    /// The kinds `kind` narrows the hook to, in kind order; empty when the
    /// hook joins every stack whose interface its component exports.
    pub kinds: Vec<HookKind>,
    /// Where the component comes from.
    pub source: SourceRef,
    /// A digest the component must match; wins over the lock.
    pub sha256: Option<Digest>,
    /// The stack the hook belongs to within each of its kinds.
    pub stack: StackName,
    /// Where `stack` is written, for errors.
    pub stack_location: Option<Location>,
    /// Named stacks the hook's imports bind to, by kind.
    pub uses: BTreeMap<HookKind, StackName>,
    /// Where `uses` is written, for errors.
    pub uses_location: Option<Location>,
    /// The hook's config.
    pub config: HookConfig,
    /// Capabilities granted to the hook.
    pub permissions: Permissions,
    /// Limit overrides.
    pub limits: LimitOverrides,
    /// How the hook's settings are exposed, by key.
    pub settings: BTreeMap<String, SettingOverride>,
    /// The entry's `[[hook]]` header and name.
    pub location: Location,
}

/// One `[[plugin]]` entry: an Agent Plugin directory and what the user
/// grants its parts. The plugin itself grants nothing (`security.md` rule
/// 2).
#[derive(Debug, Clone)]
pub struct PluginEntry {
    /// Where the plugin directory is.
    pub source: PluginSource,
    /// The grants of the plugin's MCP servers: `http`, `env` and `process`,
    /// where `process` may name a program in the plugin as `./bin/x`.
    pub permissions: Permissions,
    /// Grants and config for the aw hooks the plugin ships, by the hook's
    /// name in the plugin.
    pub hooks: BTreeMap<String, PluginHookGrants>,
    /// Whether the plugin's skills are loaded (`skills = false` leaves them
    /// out).
    pub skills: bool,
    /// Whether the plugin's MCP servers are loaded (`mcp = false` leaves
    /// them out).
    pub mcp: bool,
    /// The entry's `[[plugin]]` header.
    pub location: Location,
}

/// Where a plugin's directory is. Two paths are equal when they resolve to
/// the same one, however each is written.
#[derive(Debug, Clone)]
pub enum PluginSource {
    /// `path = "…"`: a directory, relative to the manifest.
    Path {
        /// As written.
        written: String,
        /// Made absolute against the manifest's directory.
        resolved: PathBuf,
    },
    /// `name = "…"`: `<aw config>/plugins/<name>`.
    Named(String),
}

impl PartialEq for PluginSource {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (PluginSource::Path { resolved, .. }, PluginSource::Path { resolved: other, .. }) => resolved == other,
            (PluginSource::Named(name), PluginSource::Named(other)) => name == other,
            _ => false,
        }
    }
}

impl Eq for PluginSource {}

impl PluginSource {
    /// The source as written: the path, or `name:<name>`.
    pub fn written(&self) -> String {
        match self {
            PluginSource::Path { written, .. } => written.clone(),
            PluginSource::Named(name) => format!("name:{name}"),
        }
    }
}

/// `hooks.<name>` of a `[[plugin]]` entry: what the manifest gives one of
/// the plugin's own aw hooks.
#[derive(Debug, Clone)]
pub struct PluginHookGrants {
    /// The hook's grants; a plugin hook has no others.
    pub permissions: Permissions,
    /// Config keys that replace the plugin's.
    pub config: Option<HookConfig>,
    /// Where `hooks.<name>` is written.
    pub location: Location,
}

/// Where a component's bytes come from. Two are equal when they resolve to
/// the same file or reference, however each is written.
#[derive(Debug, Clone)]
pub enum SourceRef {
    /// A local file, as written in the manifest and resolved to an absolute path.
    Path {
        /// The path as written.
        written: String,
        /// The path made absolute against the manifest's directory.
        resolved: PathBuf,
    },
    /// A component in an OCI registry, written as `oci://…` or
    /// `aw:<name>@<version>`.
    Oci {
        /// The source as written.
        written: String,
        /// Where it is published.
        reference: OciReference,
    },
}

impl PartialEq for SourceRef {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (SourceRef::Path { resolved, .. }, SourceRef::Path { resolved: other, .. }) => resolved == other,
            (SourceRef::Oci { reference, .. }, SourceRef::Oci { reference: other, .. }) => reference == other,
            _ => false,
        }
    }
}

impl Eq for SourceRef {}

impl SourceRef {
    /// A local file source, resolving `written` against `base`.
    pub fn path(written: impl Into<String>, base: &Path) -> Self {
        let written = written.into();
        let resolved = base.join(&written);
        SourceRef::Path { written, resolved }
    }

    /// A registry source: `oci://…` or `aw:<name>@<version>`.
    pub fn oci(written: impl Into<String>) -> Result<Self, InvalidReference> {
        let written = written.into();
        let reference = OciReference::parse(&written)?;
        Ok(SourceRef::Oci { written, reference })
    }

    /// The source as written in the manifest.
    pub fn written(&self) -> &str {
        match self {
            SourceRef::Path { written, .. } | SourceRef::Oci { written, .. } => written,
        }
    }
}

impl fmt::Display for SourceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.written())
    }
}

/// The name of a stack within a hook kind. Hooks without `stack` are in the
/// kind's main stack.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StackName(String);

impl StackName {
    /// The main stack of every kind.
    pub fn main() -> Self {
        Self("main".to_string())
    }

    /// The stack's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StackName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for StackName {
    type Err = InvalidName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        validate_name(s).map(|()| Self(s.to_string()))
    }
}

/// A hook or stack name with characters aw does not allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidName;

/// The placeholders an fs grant's host path may hold: the directory aw was
/// started in, the user's home directory, and, as the whole path, the
/// directories given with `--add-dir`.
pub const PLACEHOLDERS: [&str; 3] = ["{cwd}", "{home}", ADD_DIR];

/// The `host` of an fs grant that stands for every directory the user gives
/// a run with `--add-dir` ([`crate::AddedDirs`]): none, one or several.
pub const ADD_DIR: &str = "{add-dir}";

/// The separator of a namespaced hook name, `<plugin>:<hook>`. Only hooks
/// from plugins are named with it, and an entry that replaces one.
pub const NAMESPACE_SEPARATOR: char = ':';

/// Checks a namespaced hook name, `<plugin>:<hook>`: two valid names joined
/// by [`NAMESPACE_SEPARATOR`].
pub fn validate_namespaced_name(name: &str) -> Result<(), InvalidName> {
    let (namespace, hook) = name.split_once(NAMESPACE_SEPARATOR).ok_or(InvalidName)?;
    if !crate::plugin::valid_plugin_name(namespace) {
        return Err(InvalidName);
    }
    validate_name(hook)
}

/// Checks that `name` is 1 to 64 lowercase letters, digits, `-` and `_`,
/// starting with a letter or digit.
pub fn validate_name(name: &str) -> Result<(), InvalidName> {
    let mut chars = name.chars();
    let valid_start = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let valid_rest = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if valid_start && valid_rest && name.len() <= 64 {
        Ok(())
    } else {
        Err(InvalidName)
    }
}

/// A hook's `config` table, before secrets are resolved.
#[derive(Clone)]
pub struct HookConfig {
    /// The table as written.
    pub table: toml::Table,
    /// Where `config` is written, or the hook entry when it has no config.
    pub location: Location,
    /// Where each nested key and value of `config` is written; empty when
    /// the config is not in a manifest file.
    pub locations: crate::config::ConfigLocations,
}

impl fmt::Debug for HookConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookConfig")
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

/// Capabilities granted to one hook. Empty means none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Permissions {
    /// Directories preopened for the hook.
    pub fs: Vec<FsGrant>,
    /// Hosts the hook may send HTTP requests to.
    pub http: Vec<HttpGrant>,
    /// URL schemes the hook may use besides `https`, which every hook has.
    pub schemes: Vec<String>,
    /// Environment variables passed to the hook and to the processes it
    /// starts.
    pub env: Vec<String>,
    /// Programs the hook may start; see [`validate_program`].
    pub process: Vec<String>,
    /// What the hook may do with the conversation.
    pub conversation: ConversationAccess,
    /// The most status lines the hook may show through `aw:host/status`;
    /// 0 for none.
    pub status: u8,
    /// Whether the hook may read from and write to the user's terminal
    /// through `aw:host/terminal`.
    pub terminal: bool,
    /// Whether the hook may read and edit the running agent's manifest
    /// through `aw:host/manifest`.
    pub manifest: bool,
    /// Whether the hook may suggest the user's next message, shown in the
    /// chat's input line, through `aw:host/terminal.suggest`.
    pub suggest: bool,
    /// Whether the hook may read stdin and write stdout as lines in stdio
    /// mode (`aw -s`), through `aw:host/stdio`.
    pub stdio: bool,
}

/// The most status lines one hook may be granted.
pub const MAX_STATUS_LINES: u8 = 8;

/// What a hook may do with the session's conversation. Every hook may read
/// it; the driver may also write it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConversationAccess {
    /// Read it: the default.
    #[default]
    Read,
    /// Also append to it and replace it.
    Write,
}

impl ConversationAccess {
    /// The value as written in `permissions.conversation`.
    pub fn as_str(self) -> &'static str {
        match self {
            ConversationAccess::Read => "read",
            ConversationAccess::Write => "write",
        }
    }
}

/// Checks that `name` is an environment variable name: ASCII letters,
/// digits and `_`, not starting with a digit. Manifests and component
/// metadata name variables the same way.
pub fn validate_env_name(name: &str) -> Result<(), String> {
    let valid = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(format!("`{name}` is not an environment variable name"))
    }
}

/// Checks a `process` grant: a program name the host looks up on its
/// `PATH`, such as `git`, or an absolute path without `.` or `..` parts.
/// Hooks must name the program exactly as granted.
pub fn validate_program(program: &str) -> Result<(), String> {
    let path = Path::new(program);
    let valid = if program.starts_with('/') {
        path.components()
            .skip(1)
            .all(|part| matches!(part, std::path::Component::Normal(_)))
            && !program.ends_with('/')
    } else {
        !program.is_empty() && !program.contains('/') && program != "." && program != ".."
    };
    if valid && !program.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Ok(())
    } else {
        Err(format!(
            "process `{program}` must be a program name found on PATH, such as `git`, or an absolute path"
        ))
    }
}

/// A directory preopened for a hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsGrant {
    /// The host directory as written; `{cwd}` stands for the directory aw was
    /// started in, `{home}` for the user's home directory and a whole
    /// `{add-dir}` for the directories given with `--add-dir`, and relative
    /// paths resolve against the manifest.
    pub host: String,
    /// The absolute path the hook sees, as written; when left out, the hook
    /// sees the directory at its own host path, so the paths it reports are
    /// the ones the user's programs use.
    pub guest: Option<String>,
    /// Whether the hook may write.
    pub mode: FsMode,
    /// Where the grant is written.
    pub location: Location,
}

/// Access to a preopened directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsMode {
    /// Read only.
    ReadOnly,
    /// Read and write.
    ReadWrite,
}

impl FsMode {
    /// The access in words: `read-only` or `read-write`.
    pub fn as_text(self) -> &'static str {
        match self {
            FsMode::ReadOnly => "read-only",
            FsMode::ReadWrite => "read-write",
        }
    }
}

impl fmt::Display for FsMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            FsMode::ReadOnly => "ro",
            FsMode::ReadWrite => "rw",
        })
    }
}

/// A host a hook may send HTTP requests to, with its port: `host:port`
/// exactly, or a pattern (`*.example.com:443`, `*:443`, `example.com:*`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HttpGrant {
    /// The host or hosts.
    pub host: HttpHost,
    /// The port; `None` for any port (`:*`).
    pub port: Option<u16>,
}

/// The host part of an [`HttpGrant`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HttpHost {
    /// Exactly this host name or address, lowercase.
    Name(String),
    /// Any subdomain of this domain (`*.example.com`), not the domain
    /// itself.
    Subdomains(String),
    /// Any public host (`*`).
    Any,
}

impl HttpGrant {
    /// An exact `host:port` grant.
    pub fn exact(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: HttpHost::Name(host.into().to_ascii_lowercase()),
            port: Some(port),
        }
    }

    /// Whether the grant is a pattern: a wildcard host or port.
    pub fn is_pattern(&self) -> bool {
        !matches!(self.host, HttpHost::Name(_)) || self.port.is_none()
    }

    /// Whether the grant names `host` exactly, whatever its port. Only such
    /// a grant reaches an address that is not public.
    pub fn names(&self, host: &str) -> bool {
        matches!(&self.host, HttpHost::Name(name) if name == host)
    }

    /// Whether the grant allows `host` (lowercase) on `port`. A wildcard
    /// host never matches an IP address or `localhost`.
    pub fn allows(&self, host: &str, port: u16) -> bool {
        if self.port.is_some_and(|granted| granted != port) {
            return false;
        }
        match &self.host {
            HttpHost::Name(name) => name == host,
            HttpHost::Subdomains(domain) => {
                !is_local_name(host)
                    && host
                        .strip_suffix(domain.as_str())
                        .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.'))
            }
            HttpHost::Any => !is_local_name(host),
        }
    }
}

/// Whether `host` is an IP address or a `localhost` name, which only an
/// exact grant reaches.
fn is_local_name(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.parse::<std::net::IpAddr>().is_ok() || bare == "localhost" || bare.ends_with(".localhost")
}

impl fmt::Display for HttpHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpHost::Name(name) => f.write_str(name),
            HttpHost::Subdomains(domain) => write!(f, "*.{domain}"),
            HttpHost::Any => f.write_str("*"),
        }
    }
}

impl fmt::Display for HttpGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.port {
            Some(port) => write!(f, "{}:{port}", self.host),
            None => write!(f, "{}:*", self.host),
        }
    }
}

impl FromStr for HttpGrant {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (host, port) = s
            .rsplit_once(':')
            .ok_or_else(|| format!("`{s}` needs a port, as in `{s}:443`"))?;
        let port = match port {
            "*" => None,
            port => Some(
                port.parse()
                    .map_err(|_| format!("`{port}` in `{s}` is not a port number or `*`"))?,
            ),
        };
        let host = host.to_ascii_lowercase();
        let pattern = |why: &str| {
            format!(
                "`{s}` is not a valid pattern: {why}; use `host:port`, `*.example.com:443`, `*:443` or `example.com:*`"
            )
        };
        let host = if host == "*" {
            if port.is_none() {
                return Err(pattern("`*:*` would be any host on any port"));
            }
            HttpHost::Any
        } else if let Some(domain) = host.strip_prefix("*.") {
            if domain.contains('*') {
                return Err(pattern("`*` may stand only for the whole leftmost label"));
            }
            if !domain.contains('.') || domain.parse::<std::net::IpAddr>().is_ok() || !valid_name(domain) {
                return Err(pattern(
                    "the part after `*.` must be a domain name, such as `example.com`",
                ));
            }
            HttpHost::Subdomains(domain.to_string())
        } else if host.contains('*') {
            return Err(pattern(
                "`*` may stand only for the whole leftmost label or the whole host",
            ));
        } else {
            let valid_host = !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'));
            if !valid_host {
                return Err(format!("`{host}` in `{s}` is not a host name"));
            }
            HttpHost::Name(host)
        };
        Ok(Self { host, port })
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .split('.')
            .all(|label| !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// Why `permissions.schemes` grants only `http`: the reason in AW0181.
pub const SCHEME_RULE: &str = "the only scheme to grant is `http`; `https` is always allowed; `file:` URLs are governed by `fs`; `data:` URLs need no grant";

/// Checks a `permissions.schemes` entry: the only scheme to grant is
/// `http`. `https` is always allowed, `file:` URLs are bounded by `fs`
/// grants and `data:` URLs need no grant, so every other entry is refused
/// with [`SCHEME_RULE`].
pub fn validate_scheme(scheme: &str) -> Result<(), String> {
    if scheme == "http" {
        Ok(())
    } else {
        Err(format!("`{scheme}` is not a scheme to grant: {SCHEME_RULE}"))
    }
}

/// The fix for a `permissions.schemes` entry [`validate_scheme`] refuses:
/// what replaces it.
pub fn scheme_fix(scheme: &str) -> String {
    let name = scheme.trim_end_matches(':').to_ascii_lowercase();
    match name.as_str() {
        "file" => format!(
            "remove `{scheme}` from `schemes` and grant the directory the hook reads with `fs` instead:\nfs = [{{ host = \"{{cwd}}\", mode = \"ro\" }}]"
        ),
        "data" => format!("remove `{scheme}` from `schemes`: `data:` URLs need no grant"),
        "https" => format!("remove `{scheme}` from `schemes`: every hook may use `https`"),
        "http" => "write the scheme in lowercase without `:`:\nschemes = [\"http\"]".to_string(),
        _ => format!("remove `{scheme}` from `schemes`; the only scheme to grant is `http`:\nschemes = [\"http\"]"),
    }
}

/// Limit overrides from a hook's `limits` table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LimitOverrides {
    /// Memory cap in MiB.
    pub memory_mb: Option<u32>,
    /// Per-call compute deadline in milliseconds.
    pub call_timeout_ms: Option<u64>,
}

/// Logging settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSettings {
    /// The lowest level written to the log file.
    pub level: LogLevel,
    /// The lowest level also shown on stderr.
    pub stderr: LogLevel,
    /// A log file replacing the default one, absolute.
    pub file: Option<PathBuf>,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            stderr: LogLevel::Warn,
            file: None,
        }
    }
}

/// Severity of a log record, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    /// Very detailed tracing.
    Trace,
    /// Debugging detail.
    Debug,
    /// Normal operation.
    Info,
    /// Something unexpected that did not stop the session.
    Warn,
    /// A failure.
    Error,
}

impl LogLevel {
    /// Every level, lowest first.
    pub const ALL: [LogLevel; 5] = [
        LogLevel::Trace,
        LogLevel::Debug,
        LogLevel::Info,
        LogLevel::Warn,
        LogLevel::Error,
    ];

    /// The level's name.
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Trace => "trace",
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        LogLevel::ALL
            .into_iter()
            .find(|level| level.as_str() == s)
            .ok_or_else(|| format!("unknown log level `{s}`, expected one of trace, debug, info, warn, error"))
    }
}

/// Role directories moved by `[aw.paths]`, absolute. The cache is not among
/// them: aw runs the compiled code in it natively, so only the user's own
/// flag or environment moves it, never a file (`security.md` rule 12).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManifestPaths {
    /// Session state and logs.
    pub state: Option<PathBuf>,
    /// Data components keep across sessions.
    pub data: Option<PathBuf>,
}

#[cfg(test)]
mod http_grant_tests {
    use super::*;

    fn grant(text: &str) -> HttpGrant {
        text.parse().unwrap()
    }

    #[test]
    fn grants_parse_as_hosts_and_patterns() {
        assert_eq!(grant("API.example.com:443"), HttpGrant::exact("api.example.com", 443));
        assert_eq!(
            grant("*.example.com:443"),
            HttpGrant {
                host: HttpHost::Subdomains("example.com".into()),
                port: Some(443)
            }
        );
        assert_eq!(grant("*:443").host, HttpHost::Any);
        assert_eq!(grant("example.com:*").port, None);
        for text in [
            "api.example.com:443",
            "*.example.com:443",
            "*:443",
            "example.com:*",
            "[::1]:8080",
        ] {
            assert_eq!(grant(text).to_string(), text);
        }
        assert!(!grant("a.com:443").is_pattern());
        assert!(grant("a.com:*").is_pattern());
        assert!(grant("*:443").is_pattern());
    }

    #[test]
    fn invalid_grants_say_why() {
        for (text, why) in [
            ("*:*", "any host on any port"),
            ("ex*.com:443", "whole leftmost label"),
            ("*.*.com:443", "whole leftmost label"),
            ("a.*.com:443", "whole leftmost label"),
            ("*.com:443", "domain name"),
            ("*.10.0.0.1:443", "domain name"),
            ("example.com", "needs a port"),
            ("example.com:http", "not a port number"),
            ("exa mple.com:443", "not a host name"),
        ] {
            let error = text.parse::<HttpGrant>().unwrap_err();
            assert!(error.contains(why), "{text}: {error}");
        }
    }

    #[test]
    fn patterns_match_subdomains_ports_and_never_local_names() {
        let sub = grant("*.example.com:443");
        assert!(sub.allows("api.example.com", 443));
        assert!(sub.allows("a.b.example.com", 443));
        assert!(!sub.allows("example.com", 443), "the apex is not a subdomain");
        assert!(!sub.allows("evilexample.com", 443));
        assert!(!sub.allows("api.example.com", 80));
        let any = grant("*:443");
        assert!(any.allows("docs.rs", 443));
        for local in ["127.0.0.1", "[::1]", "localhost", "db.localhost", "10.0.0.5"] {
            assert!(!any.allows(local, 443), "{local}");
        }
        let ports = grant("example.com:*");
        assert!(ports.allows("example.com", 8443));
        assert!(!ports.allows("api.example.com", 443));
        assert!(grant("localhost:11434").allows("localhost", 11434));
        assert!(grant("localhost:11434").names("localhost"));
        assert!(!any.names("docs.rs"));
    }

    #[test]
    fn http_is_the_only_scheme_to_grant() {
        assert_eq!(validate_scheme("http"), Ok(()));
        for scheme in ["file", "data", "ftp", "https", "svn+ssh", "HTTP", "http:", ""] {
            assert_eq!(
                validate_scheme(scheme),
                Err(format!(
                    "`{scheme}` is not a scheme to grant: the only scheme to grant is `http`; `https` is always allowed; `file:` URLs are governed by `fs`; `data:` URLs need no grant"
                )),
                "{scheme}"
            );
        }
    }

    #[test]
    fn scheme_fixes_say_what_replaces_the_grant() {
        assert_eq!(
            scheme_fix("file"),
            "remove `file` from `schemes` and grant the directory the hook reads with `fs` instead:\nfs = [{ host = \"{cwd}\", mode = \"ro\" }]"
        );
        assert_eq!(
            scheme_fix("data"),
            "remove `data` from `schemes`: `data:` URLs need no grant"
        );
        assert_eq!(
            scheme_fix("https"),
            "remove `https` from `schemes`: every hook may use `https`"
        );
        assert_eq!(
            scheme_fix("ftp"),
            "remove `ftp` from `schemes`; the only scheme to grant is `http`:\nschemes = [\"http\"]"
        );
        for scheme in ["HTTP", "http:"] {
            assert_eq!(
                scheme_fix(scheme),
                "write the scheme in lowercase without `:`:\nschemes = [\"http\"]"
            );
        }
    }
}
