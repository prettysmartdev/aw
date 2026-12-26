//! [`ResolvedManifest`]: a manifest merged with the defaults and the
//! environment, validated and ready for the engine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::add_dirs::{AddedDirs, guest_path};
use crate::config::{ConfigPath, ResolvedConfig, UnsetVariables};
use crate::defaults::{DefaultHook, Defaults};
use crate::digest::Digest;
use crate::env::ProcessEnv;
use crate::fs::Links;
use crate::home::AwHome;
use crate::layers::{Layer, LayerHook, UserLayer, merge};
use crate::manifest::{
    ADD_DIR, Alias, ConversationAccess, FsMode, HookConfig, HookEntry, HookKind, HttpGrant, LogSettings, Manifest,
    ManifestError, NAMESPACE_SEPARATOR, PluginEntry, PluginSource, SettingOverride, SourceRef, StackName,
    TerminalSettings,
};
use crate::paths::{PathOverrides, RolePaths};
use crate::plugin::PluginManifest;
use crate::source::Location;
use crate::source::SourceFile;

/// The default memory cap of a hook, in MiB.
pub const DEFAULT_MEMORY_MB: u32 = 256;
/// The default per-call compute deadline of a hook, in milliseconds.
pub const DEFAULT_CALL_TIMEOUT_MS: u64 = 30_000;

/// A manifest with defaults merged, secrets resolved, paths made absolute and
/// every cross-reference checked.
#[derive(Clone)]
pub struct ResolvedManifest {
    manifest_path: PathBuf,
    directory: PathBuf,
    label: String,
    hooks: Vec<ResolvedHook>,
    driver: Option<usize>,
    driver_required: bool,
    bound: bool,
    needs_approval: bool,
    log: LogSettings,
    paths: RolePaths,
    aliases: Vec<Alias>,
    terminal: TerminalSettings,
    text: String,
    defaults: bool,
    removed: Vec<String>,
    requires: Option<String>,
    pins: BTreeMap<String, Digest>,
    plugins: Vec<ResolvedPlugin>,
    warnings: Vec<Arc<ManifestError>>,
}

impl std::fmt::Debug for ResolvedManifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedManifest")
            .field("manifest_path", &self.manifest_path)
            .field("hooks", &self.hooks)
            .finish_non_exhaustive()
    }
}

/// A plugin the manifest loads, read and checked. Two are equal when they
/// are the same directory with the same files, wherever and however each
/// entry is written.
#[derive(Debug, Clone)]
pub struct ResolvedPlugin {
    /// Its name, from `plugin.json`: the prefix of its hooks' names.
    pub name: String,
    /// The `[[plugin]]` entry's source as written, which the lock pins it
    /// by.
    pub source: String,
    /// The plugin directory, symbolic links resolved.
    pub root: PathBuf,
    /// Its own data directory, `<data>/plugins/<name>`.
    pub data: PathBuf,
    /// The digest of its files when it was read.
    pub digest: Digest,
    /// The `[[plugin]]` entry.
    pub location: Location,
}

impl ResolvedPlugin {
    /// Whether its files are still those of [`digest`](Self::digest). Reads
    /// all of them; files that cannot be read are not.
    pub fn is_unchanged(&self) -> bool {
        crate::plugin::tree_digest(&self.root).is_ok_and(|digest| digest == self.digest)
    }

    /// That its files are not those it was pinned with.
    pub fn changed(&self) -> ManifestError {
        ManifestError::PluginChanged {
            plugin: self.name.clone(),
            location: self.location.clone(),
        }
    }
}

impl PartialEq for ResolvedPlugin {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.root == other.root && self.data == other.data && self.digest == other.digest
    }
}

impl Eq for ResolvedPlugin {}

/// One hook, ready to load.
#[derive(Debug, Clone)]
pub struct ResolvedHook {
    /// Unique name.
    pub name: String,
    /// The kinds the manifest's `kind` narrows the hook to, in kind order;
    /// empty when it joins every kind its component exports.
    pub declared_kinds: Vec<HookKind>,
    /// The kinds whose stacks the hook joins, in kind order: what its
    /// component exports, narrowed by `kind`. Empty until
    /// [`ResolvedManifest::bind_kinds`] knows the exports.
    pub kinds: Vec<HookKind>,
    /// The stack it belongs to within each of its kinds.
    pub stack: StackName,
    /// Where the component comes from.
    pub source: SourceRef,
    /// A digest the component must match, from the manifest or the release.
    pub sha256: Option<Digest>,
    /// Named stacks its imports bind to, by kind; other kinds bind to the
    /// main stack.
    pub uses: BTreeMap<HookKind, StackName>,
    /// Config for `wasi:config`, secrets resolved; see
    /// [`ResolvedManifest::unset`] for one without all of them.
    pub config: ResolvedConfig,
    /// Granted capabilities.
    pub grants: Grants,
    /// Memory cap and call deadline.
    pub limits: Limits,
    /// Whether the hook comes from the manifest or the defaults.
    pub origin: HookOrigin,
    /// Whether its entry says `replace = true`, so it stands in the place
    /// of the hook it replaces and not where the entry is written.
    pub replaces: bool,
    /// Where `stack` and `uses` are written, for errors.
    pub written: WrittenAt,
    /// How the manifest exposes the hook's settings, by key.
    pub settings: BTreeMap<String, SettingOverride>,
}

/// Where fields of a hook's manifest entry are written, for errors found
/// once the hook's kinds are known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WrittenAt {
    /// The `stack` field.
    pub stack: Option<Location>,
    /// The `uses` field.
    pub uses: Option<Location>,
    /// The `config` field, or the entry when it has none.
    pub config: Option<Location>,
    /// Where each nested key and value of `config` is written.
    pub config_locations: crate::config::ConfigLocations,
}

/// A secret reference in a hook's config whose variable is not set; see
/// [`ResolvedManifest::unset`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsetReference {
    /// The hook.
    pub hook: String,
    /// The environment variable.
    pub var: String,
    /// Where the reference is in the hook's config.
    pub path: ConfigPath,
    /// Where it is written, else the `config` field.
    pub location: Location,
}

impl ResolvedHook {
    /// The config its component gets, in key order, or
    /// [`ManifestError::MissingSecret`] when a variable it reads is not
    /// set.
    pub fn config_values(&self) -> Result<Vec<(String, String)>, ManifestError> {
        self.config.values().map_err(|unset| unset.missing(&self.name))
    }

    /// The manifest entry the hook comes from, if any.
    pub fn location(&self) -> Option<&Location> {
        match &self.origin {
            HookOrigin::Manifest(location) => Some(location),
            HookOrigin::Plugin { location, .. } => Some(location),
            HookOrigin::Default => None,
        }
    }

    /// Whether the hook may append to and replace the conversation: the
    /// driver always, any other hook only with a `conversation = "write"`
    /// grant.
    pub fn writes_conversation(&self) -> bool {
        self.joins(HookKind::Driver) || self.grants.conversation == ConversationAccess::Write
    }

    /// Whether the hook joins the stacks of `kind`.
    pub fn joins(&self, kind: HookKind) -> bool {
        self.kinds.contains(&kind)
    }

    /// The kinds the hook joins, written for the user: `model`, or
    /// `output, prompt`.
    pub fn kinds_text(&self) -> String {
        self.kinds
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// A file a hook's config names, whose contents decide what the hook runs
/// outside the sandbox; see [`ResolvedManifest::referenced_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferencedFile {
    /// The hook whose config names it.
    pub hook: String,
    /// The path as the config writes it.
    pub written: String,
    /// The file on the host; none when the path names no file the hook
    /// can read.
    pub host: Option<PathBuf>,
}

/// The host file a hook with the `fs` grants reads as `written`, as
/// `aw-mcp` resolves its `file`.
fn referenced_host(written: &str, fs: &[Preopen]) -> Option<PathBuf> {
    if written.is_empty() || written.split('/').any(|part| part == "..") {
        return None;
    }
    if !written.starts_with('/') {
        return Some(fs.first()?.host.join(written));
    }
    // The grant whose guest path holds it; the longest when grants nest.
    fs.iter()
        .filter_map(|preopen| {
            let guest = preopen.guest.trim_end_matches('/');
            let rest = written.strip_prefix(guest)?;
            (rest.is_empty() || rest.starts_with('/'))
                .then(|| (guest.len(), preopen.host.join(rest.trim_start_matches('/'))))
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, host)| host)
}

impl Grants {
    /// The opt-in to the directories given with `--add-dir`, as it is
    /// written wherever grants are shown: `fs any directory given with
    /// --add-dir (read-write)`.
    pub fn add_dirs_text(mode: FsMode) -> String {
        format!("fs any directory given with --add-dir ({})", mode.as_text())
    }

    /// The host file a hook with these grants reads as a `file` config
    /// value of `written`, when the hook may start programs and so the
    /// file's contents decide what runs outside the sandbox; see
    /// [`ResolvedManifest::referenced_files`]. None for a hook with no
    /// `process` grant and for a path that names no file it can read.
    pub fn referenced_file(&self, written: &str) -> Option<PathBuf> {
        if self.process.is_empty() {
            return None;
        }
        referenced_host(written, &self.fs)
    }
}

/// Where a resolved hook comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOrigin {
    /// A `[[hook]]` entry in the manifest.
    Manifest(Location),
    /// The release's defaults.
    Default,
    /// A plugin's part or one of its own aw hooks.
    Plugin {
        /// The plugin's name.
        plugin: String,
        /// Its `[[plugin]]` entry.
        location: Location,
    },
}

/// Capabilities granted to one hook.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants {
    /// Preopened directories, those given with `--add-dir` last.
    pub fs: Vec<Preopen>,
    /// The access the hook has to every directory the user gives a run with
    /// `--add-dir`, when its entry opts in with `{add-dir}`. A grant of its
    /// own, also in a run that gives none; those given are in
    /// [`fs`](Self::fs).
    pub add_dirs: Option<FsMode>,
    /// HTTP destinations.
    pub http: Vec<HttpGrant>,
    /// URL schemes besides `https`, which every hook has: only `http`.
    pub schemes: Vec<String>,
    /// Environment variables passed through, to the hook and to the
    /// processes it starts.
    pub env: Vec<String>,
    /// Programs the hook may start, as written in the manifest.
    pub process: Vec<String>,
    /// What the hook may do with the conversation, as granted. The driver
    /// writes it whatever this says; see [`ResolvedHook::writes_conversation`].
    pub conversation: ConversationAccess,
    /// The most status lines the hook may show; 0 for none.
    pub status: u8,
    /// Whether the hook may read from and write to the user's terminal.
    pub terminal: bool,
    /// Whether the hook may read and edit the running agent's manifest.
    pub manifest: bool,
    /// Whether the hook may suggest the user's next message.
    pub suggest: bool,
    /// Whether the hook may use stdin and stdout as lines in stdio mode.
    pub stdio: bool,
}

/// A directory preopened for a hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preopen {
    /// The host directory, absolute, symbolic links resolved.
    pub host: PathBuf,
    /// The path the hook sees: the grant's `guest`, or else the host path
    /// itself.
    pub guest: String,
    /// Read only or read-write.
    pub mode: FsMode,
    /// Whether the hook has it only because the user gave it with
    /// `--add-dir`: for this run, not by the manifest's own word.
    pub added: bool,
}

/// Resource limits of one hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Memory cap in MiB.
    pub memory_mb: u32,
    /// The most compute time, in milliseconds, one call may use.
    pub call_timeout_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_mb: DEFAULT_MEMORY_MB,
            call_timeout_ms: DEFAULT_CALL_TIMEOUT_MS,
        }
    }
}

/// Builds a [`ResolvedManifest`]; see [`ResolvedManifest::builder`].
#[derive(Debug)]
pub struct ResolvedManifestBuilder<'a> {
    manifest: Manifest,
    env: &'a ProcessEnv,
    home: &'a AwHome,
    defaults: Defaults,
    overrides: PathOverrides,
    name: Option<String>,
    directory: Option<PathBuf>,
    driver_required: bool,
    needs_approval: bool,
    unset: UnsetVariables,
    add_dirs: AddedDirs,
}

impl ResolvedManifest {
    /// Starts resolving `manifest` in `env`, with the aw home `home`.
    pub fn builder<'a>(manifest: Manifest, env: &'a ProcessEnv, home: &'a AwHome) -> ResolvedManifestBuilder<'a> {
        ResolvedManifestBuilder {
            manifest,
            env,
            home,
            defaults: Defaults::builtin(env),
            overrides: PathOverrides::default(),
            name: None,
            directory: None,
            driver_required: true,
            needs_approval: false,
            unset: UnsetVariables::default(),
            add_dirs: AddedDirs::default(),
        }
    }

    /// The manifest file.
    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    /// The directory that counts as the manifest's own when a reload is
    /// classified: the file's, unless
    /// [`directory`](ResolvedManifestBuilder::directory) gave another.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The lock file beside the manifest: `<stem>.lock`, so `aw.toml` keeps
    /// `aw.lock` and `manifests/default.toml` keeps `manifests/default.lock`.
    pub fn lock_path(&self) -> PathBuf {
        crate::lock::lock_path(&self.manifest_path)
    }

    /// A short label for logs: the manifest's name, else its file stem.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The chat's line history for this manifest:
    /// `state/history/<label>-<digest of the manifest path>`, so two projects'
    /// `aw.toml` keep separate histories.
    pub fn history_file(&self) -> PathBuf {
        let digest = crate::Digest::of(self.manifest_path.to_string_lossy().as_bytes()).short();
        self.paths
            .state_dir()
            .join("history")
            .join(format!("{}-{digest}", self.label))
    }

    /// Every hook: manifest entries in file order, then the defaults.
    pub fn hooks(&self) -> &[ResolvedHook] {
        &self.hooks
    }

    /// The hook named `name`.
    pub fn hook(&self, name: &str) -> Option<&ResolvedHook> {
        self.hooks.iter().find(|hook| hook.name == name)
    }

    /// The session's one driver, once the kinds are bound; none when built
    /// [`without_driver`](ResolvedManifestBuilder::without_driver) and no
    /// hook is one.
    pub fn driver(&self) -> Option<&ResolvedHook> {
        self.driver.and_then(|index| self.hooks.get(index))
    }

    /// The hooks of one stack, outermost first, once the kinds are bound.
    pub fn stack(&self, kind: HookKind, stack: &StackName) -> impl Iterator<Item = &ResolvedHook> {
        let stack = stack.clone();
        self.hooks
            .iter()
            .filter(move |hook| hook.joins(kind) && hook.stack == stack)
    }

    /// Whether [`bind_kinds`](Self::bind_kinds) has run.
    pub fn is_bound(&self) -> bool {
        self.bound
    }

    /// Sets each hook's kinds to those `kinds` gives for its name, which the
    /// engine reads from its component's exports and narrows by `kind`, and
    /// checks what depends on them: one driver, no `stack` on the driver,
    /// and a hook in every stack `uses` names.
    pub fn bind_kinds(&mut self, kinds: &BTreeMap<String, Vec<HookKind>>) -> Result<(), ManifestError> {
        for hook in &mut self.hooks {
            let mut bound = kinds.get(&hook.name).cloned().unwrap_or_default();
            bound.sort();
            bound.dedup();
            hook.kinds = bound;
            if hook.joins(HookKind::Driver)
                && let Some(location) = &hook.written.stack
            {
                return Err(ManifestError::DriverStack {
                    hook: hook.name.clone(),
                    location: location.clone(),
                });
            }
        }
        self.driver = match check_one_driver(&self.hooks, &self.manifest_path) {
            Err(ManifestError::NoDriver { .. }) if !self.driver_required => None,
            driver => Some(driver?),
        };
        check_uses(&self.hooks)?;
        self.bound = true;
        Ok(())
    }

    /// Binds each hook to the kinds the hook of the same name has in
    /// `running`, a bound manifest that [`classify`](crate::manifest::classify)
    /// finds no change from: what the session runs when a reload changes
    /// nothing, with this file's text. Unbound, the manifest a later reload
    /// is classified against would have no kinds and no driver.
    pub fn bind_kinds_from(&mut self, running: &ResolvedManifest) -> Result<(), ManifestError> {
        let kinds = running
            .hooks
            .iter()
            .map(|hook| (hook.name.clone(), hook.kinds.clone()))
            .collect();
        self.bind_kinds(&kinds)
    }

    /// Whether the user did not choose this manifest, so it runs only once
    /// they approve it (`security.md` rule 26).
    pub fn needs_approval(&self) -> bool {
        self.needs_approval
    }

    /// Which links aw writes through when it writes the manifest file or
    /// its lock.
    pub fn links(&self) -> Links {
        Links::of_manifest(self.needs_approval)
    }

    /// Logging settings.
    pub fn log(&self) -> &LogSettings {
        &self.log
    }

    /// Where this run writes.
    pub fn paths(&self) -> &RolePaths {
        &self.paths
    }

    /// How aw reports its state to the terminal (`[aw.terminal]`).
    pub fn terminal(&self) -> &TerminalSettings {
        &self.terminal
    }

    /// The manifest's `[aw.aliases]`, in name order.
    pub fn aliases(&self) -> &[Alias] {
        &self.aliases
    }

    /// Whether any hook takes the directories given with `--add-dir`.
    pub fn takes_added_dirs(&self) -> bool {
        self.hooks.iter().any(|hook| hook.grants.add_dirs.is_some())
    }

    /// The manifest file's text, as read.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the release's default hooks are merged in (`[aw] defaults`).
    pub fn uses_defaults(&self) -> bool {
        self.defaults
    }

    /// The names `[aw] remove` drops from the layers below, as written.
    pub fn removed(&self) -> &[String] {
        &self.removed
    }

    /// The manifest's `[aw] requires`, as written.
    pub fn requires(&self) -> Option<&str> {
        self.requires.as_deref()
    }

    /// Records the digests `lock` pins for the manifest's own hooks, so
    /// [`digest_of`](Self::digest_of) knows the bytes each runs from.
    pub fn pin(&mut self, lock: &crate::Lockfile) {
        self.pins = self
            .hooks
            .iter()
            .filter(|hook| matches!(hook.origin, HookOrigin::Manifest(_)))
            .filter_map(|hook| {
                lock.pin(&hook.name, hook.source.written())
                    .map(|digest| (hook.name.clone(), *digest))
            })
            .collect();
    }

    /// Takes over the digests `running` has pinned, by hook name: for a
    /// copy of the same hooks whose sources are written differently.
    pub fn pin_from(&mut self, running: &ResolvedManifest) {
        self.pins = running.pins.clone();
    }

    /// The plugins the manifest loads, in file order.
    pub fn plugins(&self) -> &[ResolvedPlugin] {
        &self.plugins
    }

    /// What was left out of the plugins and why: warnings to show, never
    /// fatal.
    pub fn warnings(&self) -> &[Arc<ManifestError>] {
        &self.warnings
    }

    /// Every secret reference whose variable is not set, by hook in
    /// manifest order. Only a manifest resolved with
    /// [`UnsetVariables::Reported`] has any, and none of a hook a later
    /// layer replaced or removed.
    pub fn unset(&self) -> Vec<UnsetReference> {
        self.hooks
            .iter()
            .flat_map(|hook| {
                hook.config.unset().map(|unset| UnsetReference {
                    hook: hook.name.clone(),
                    var: unset.reference.var.clone(),
                    path: unset.reference.path.clone(),
                    location: unset.location.clone(),
                })
            })
            .collect()
    }

    /// Fails with [`ManifestError::MissingSecret`] when a hook's config
    /// reads a variable that is not set: before a session is made of it.
    pub fn require_variables(&self) -> Result<(), ManifestError> {
        self.hooks.iter().try_for_each(|hook| hook.config_values().map(drop))
    }

    /// Creates each plugin's data directory, `<data>/plugins/<name>`,
    /// which its hooks are granted. Resolving a manifest only names the
    /// directory; it is made here, when the manifest's components are
    /// loaded, which is after the user approved a manifest they did not
    /// choose (`security.md` rule 26).
    pub fn create_plugin_data(&self) -> Result<(), ManifestError> {
        for plugin in &self.plugins {
            let missing = || ManifestError::GrantPathMissing {
                hook: format!("{}{NAMESPACE_SEPARATOR}mcp", plugin.name),
                path: plugin.data.clone(),
                location: plugin.location.clone(),
            };
            std::fs::create_dir_all(&plugin.data).map_err(|_| missing())?;
            // The grant names the directory itself: one that is now a link
            // to another place is not the one that was resolved.
            if plugin.data.canonicalize().ok().as_deref() != Some(plugin.data.as_path()) {
                return Err(missing());
            }
        }
        Ok(())
    }

    /// The files hooks' configs name whose contents decide what runs
    /// outside the sandbox: for every hook that holds a `process` grant
    /// and has a string config key `file` (as `aw-mcp` does for its
    /// `mcp.json`), that file. A relative path is in the host directory of
    /// the hook's first `fs` grant; a path starting with `/` is a path as
    /// the hook sees it, mapped through its `fs` grants. An empty path,
    /// one with a `..` part and one no grant holds name no file the hook
    /// can read: its `host` is none.
    pub fn referenced_files(&self) -> Vec<ReferencedFile> {
        self.hooks
            .iter()
            .filter(|hook| !hook.grants.process.is_empty())
            .filter_map(|hook| {
                let is_string = hook
                    .config
                    .shapes()
                    .any(|(key, shape)| key == "file" && matches!(shape, crate::Shape::String(_)));
                let written = hook.config.get("file").filter(|_| is_string)?;
                Some(ReferencedFile {
                    hook: hook.name.clone(),
                    written: written.to_string(),
                    host: referenced_host(written, &hook.grants.fs),
                })
            })
            .collect()
    }

    /// Checks each plugin's files, as they were read, against the tree
    /// digest `lock` pins (AW0325). A plugin `lock` does not pin yet passes.
    /// Writes nothing, so it may run before the user approves anything.
    pub fn verify_plugins(&self, lock: &crate::Lockfile) -> Result<(), ManifestError> {
        let changed = self.plugins.iter().find(|plugin| {
            lock.plugin_pin(&plugin.name, &plugin.source)
                .is_some_and(|pinned| *pinned != plugin.digest)
        });
        changed.map_or(Ok(()), |plugin| Err(plugin.changed()))
    }

    /// Checks the plugins with [`verify_plugins`](Self::verify_plugins) when
    /// `verify`, then pins the digest of each plugin as it is. Drops pins of
    /// plugins no longer loaded. Creates the plugins' data directories first.
    pub fn check_plugins(&self, lock: &mut crate::Lockfile, verify: bool) -> Result<(), ManifestError> {
        self.create_plugin_data()?;
        if verify {
            self.verify_plugins(lock)?;
        }
        for plugin in &self.plugins {
            lock.set_plugin(&plugin.name, &plugin.source, plugin.digest);
        }
        lock.retain_plugins(self.plugins.iter().map(|plugin| plugin.name.as_str()));
        Ok(())
    }

    /// The files of the plugins whose change needs a reload: each
    /// `plugin.json` and `mcp.json`.
    pub fn plugin_files(&self) -> Vec<PathBuf> {
        self.plugins
            .iter()
            .flat_map(|plugin| [plugin.root.join("plugin.json"), plugin.root.join("mcp.json")])
            .collect()
    }

    /// The digest `hook`'s bytes must match: its `sha256`, else the one the
    /// lock pins, once [`pin`](Self::pin) has read the lock.
    pub fn digest_of(&self, hook: &ResolvedHook) -> Option<Digest> {
        hook.sha256.or_else(|| self.pins.get(&hook.name).copied())
    }

    /// The digest of the files of the plugin `hook` is a part of, when it
    /// can read files or start programs, and so use them. When it changes,
    /// the hook needs a new instance, as when its bytes change.
    pub fn plugin_digest_of(&self, hook: &ResolvedHook) -> Option<Digest> {
        if hook.grants.fs.is_empty() && hook.grants.process.is_empty() {
            return None;
        }
        let (name, _) = hook.name.split_once(NAMESPACE_SEPARATOR)?;
        let plugin = self.plugins.iter().find(|plugin| plugin.name == name)?;
        Some(plugin.digest)
    }

    /// Runs each hook with the config `settings` gives it: its own, with
    /// declared defaults and flags applied. Only config changes: grants,
    /// limits, kinds, stacks and sources stay as they are.
    pub fn apply_settings(&mut self, settings: &crate::Settings) {
        for hook in &mut self.hooks {
            if let Some(config) = settings.config_for(&hook.name) {
                hook.config = config;
            }
        }
    }
}

impl ResolvedManifestBuilder<'_> {
    /// Uses `defaults` instead of the release's built-in defaults.
    pub fn defaults(mut self, defaults: Defaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// Applies role overrides from command-line flags.
    pub fn overrides(mut self, overrides: PathOverrides) -> Self {
        self.overrides = overrides;
        self
    }

    /// Names the manifest, for named manifests in the aw home.
    pub fn name(mut self, name: Option<String>) -> Self {
        self.name = name;
        self
    }

    /// Counts `directory` as the manifest's own when a reload is
    /// classified ([`ResolvedManifest::directory`]): for a fork, the
    /// directory of the manifest it was made from. Relative paths in the
    /// file still resolve against the file's directory.
    pub fn directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    /// Marks the manifest as one the user did not choose
    /// ([`LocatedManifest::needs_approval`](crate::LocatedManifest)).
    pub fn needs_approval(mut self, needs_approval: bool) -> Self {
        self.needs_approval = needs_approval;
        self
    }

    /// Treats references to unset variables as `unset` says: an error by
    /// default, or listed by [`ResolvedManifest::unset`] for a command that
    /// starts no hook.
    pub fn unset_variables(mut self, unset: UnsetVariables) -> Self {
        self.unset = unset;
        self
    }

    /// Gives `add_dirs`, what the user named with `--add-dir`, to the hooks
    /// whose entries opt in with `{add-dir}`, and to no other.
    pub fn add_dirs(mut self, add_dirs: AddedDirs) -> Self {
        self.add_dirs = add_dirs;
        self
    }

    /// Accepts a manifest without a driver, for running single hooks, as
    /// the hook test harness does. More than one driver is still an error.
    pub fn without_driver(mut self) -> Self {
        self.driver_required = false;
        self
    }

    /// Merges the layers, resolves and validates: the defaults, then the
    /// manifest, as [`crate::layers`] describes.
    pub fn build(self) -> Result<ResolvedManifest, ManifestError> {
        let manifest = &self.manifest;
        let mut layers = Vec::new();
        if manifest.defaults {
            layers.push(Layer::defaults(
                self.defaults
                    .hooks()
                    .iter()
                    .map(|default| (default.name.clone(), from_default(default))),
            ));
        }
        let paths = RolePaths::resolve(self.home, &self.overrides, self.env, &manifest.paths, &manifest.log);
        let mut plugins = Vec::new();
        let mut warnings = Vec::new();
        for entry in &manifest.plugins {
            let (plugin, hooks) = self.plugin(entry, &paths, &mut warnings)?;
            layers.push(Layer::plugin(
                &plugin.name,
                hooks
                    .into_iter()
                    .map(|(name, hook)| (name, Some(entry.location.clone()), hook)),
            ));
            plugins.push(plugin);
        }
        let entries = manifest
            .hooks
            .iter()
            .map(|entry| {
                Ok(LayerHook {
                    name: entry.name.clone(),
                    replace: entry.replace,
                    location: Some(entry.location.clone()),
                    value: self.resolve_entry(entry)?,
                })
            })
            .collect::<Result<_, ManifestError>>()?;
        layers.push(Layer::user(UserLayer::Manifest, entries, manifest.remove.clone()));
        let hooks = merge(layers)?.into_iter().map(|merged| merged.value).collect();
        let label = self.name.clone().unwrap_or_else(|| {
            manifest
                .path()
                .file_stem()
                .map_or_else(|| "manifest".to_string(), |stem| stem.to_string_lossy().into_owned())
        });
        Ok(ResolvedManifest {
            manifest_path: manifest.path().to_path_buf(),
            directory: self.directory.clone().unwrap_or_else(|| manifest.dir().to_path_buf()),
            label,
            hooks,
            driver: None,
            driver_required: self.driver_required,
            bound: false,
            needs_approval: self.needs_approval,
            log: manifest.log.clone(),
            paths,
            aliases: manifest.aliases.clone(),
            terminal: manifest.terminal.clone(),
            text: manifest.file().text().to_string(),
            defaults: manifest.defaults,
            removed: manifest.remove.iter().map(|removal| removal.name.clone()).collect(),
            requires: manifest.requires.clone(),
            pins: BTreeMap::new(),
            plugins,
            warnings: warnings.into_iter().map(Arc::new).collect(),
        })
    }

    fn resolve_entry(&self, entry: &HookEntry) -> Result<ResolvedHook, ManifestError> {
        let defaults = Limits::default();
        Ok(ResolvedHook {
            name: entry.name.clone(),
            declared_kinds: entry.kinds.clone(),
            kinds: Vec::new(),
            stack: entry.stack.clone(),
            source: entry.source.clone(),
            sha256: entry.sha256,
            uses: entry.uses.clone(),
            config: ResolvedConfig::resolve(&entry.config, &entry.name, self.env, self.unset)?,
            grants: self.grants(entry)?,
            limits: Limits {
                memory_mb: entry.limits.memory_mb.unwrap_or(defaults.memory_mb),
                call_timeout_ms: entry.limits.call_timeout_ms.unwrap_or(defaults.call_timeout_ms),
            },
            origin: HookOrigin::Manifest(entry.location.clone()),
            replaces: entry.replace,
            written: WrittenAt {
                stack: entry.stack_location.clone(),
                uses: Some(entry.uses_location.clone().unwrap_or_else(|| entry.location.clone())),
                config: Some(entry.config.location.clone()),
                config_locations: entry.config.locations.clone(),
            },
            settings: entry.settings.clone(),
        })
    }

    fn grants(&self, entry: &HookEntry) -> Result<Grants, ManifestError> {
        let cwd = self.env.cwd().to_string_lossy();
        let mut fs: Vec<Preopen> = Vec::new();
        let mut opt_in = None;
        for grant in &entry.permissions.fs {
            if grant.host == ADD_DIR {
                opt_in = Some(grant);
                continue;
            }
            let mut host = grant.host.replace("{cwd}", &cwd);
            if host.contains("{home}") {
                let home = self.env.home_dir().ok_or_else(|| ManifestError::NoHomeForGrant {
                    hook: entry.name.clone(),
                    location: grant.location.clone(),
                })?;
                host = host.replace("{home}", &home.to_string_lossy());
            }
            let host = self.manifest.dir().join(host);
            let missing = |path: PathBuf| ManifestError::GrantPathMissing {
                hook: entry.name.clone(),
                path,
                location: grant.location.clone(),
            };
            if !host.is_dir() {
                return Err(missing(host));
            }
            // Symbolic links resolved, as the working directory of a
            // program started there is: `pwd` in it prints this path.
            let host = host.canonicalize().map_err(|_| missing(host.clone()))?;
            let guest = match &grant.guest {
                Some(guest) => guest.clone(),
                None => guest_path(&host).ok_or_else(|| ManifestError::GrantGuestPath {
                    path: host.clone(),
                    hook: entry.name.clone(),
                    location: grant.location.clone(),
                })?,
            };
            if fs.iter().any(|preopen| preopen.guest == guest) {
                return Err(ManifestError::DuplicateGuestPath {
                    hook: entry.name.clone(),
                    guest,
                    location: grant.location.clone(),
                });
            }
            fs.push(Preopen {
                host,
                guest,
                mode: grant.mode,
                added: false,
            });
        }
        if let Some(grant) = opt_in {
            self.add_dirs.check()?;
            // After every other grant, wherever the entry stands: relative
            // paths and programs start in the first.
            for host in self.add_dirs.iter() {
                // The manifest's own grant of the directory keeps its mode
                // and its guest path.
                if fs.iter().any(|preopen| preopen.host == host) {
                    continue;
                }
                let guest = guest_path(host).ok_or_else(|| ManifestError::AddedDirPath {
                    path: host.to_path_buf(),
                })?;
                if fs.iter().any(|preopen| preopen.guest == guest) {
                    return Err(ManifestError::DuplicateGuestPath {
                        hook: entry.name.clone(),
                        guest,
                        location: grant.location.clone(),
                    });
                }
                fs.push(Preopen {
                    host: host.to_path_buf(),
                    guest,
                    mode: grant.mode,
                    added: true,
                });
            }
        }
        Ok(Grants {
            fs,
            add_dirs: opt_in.map(|grant| grant.mode),
            http: entry.permissions.http.clone(),
            schemes: entry.permissions.schemes.clone(),
            env: entry.permissions.env.clone(),
            process: entry.permissions.process.clone(),
            conversation: entry.permissions.conversation,
            status: entry.permissions.status,
            terminal: entry.permissions.terminal,
            manifest: entry.permissions.manifest,
            suggest: entry.permissions.suggest,
            stdio: entry.permissions.stdio,
        })
    }
}

impl ResolvedManifestBuilder<'_> {
    /// Reads the plugin `entry` names and expands it into its hooks, named
    /// as in the plugin: `skills` for its skills, `mcp` for its MCP
    /// servers, and the aw hooks it ships under `dev.prettysmart.aw`. A
    /// broken part is left out with a warning in `warnings`; a broken
    /// `plugin.json` is an error.
    fn plugin(
        &self,
        entry: &PluginEntry,
        paths: &RolePaths,
        warnings: &mut Vec<ManifestError>,
    ) -> Result<(ResolvedPlugin, Vec<(String, ResolvedHook)>), ManifestError> {
        let written = entry.source.written();
        let dir = match &entry.source {
            PluginSource::Path { resolved, .. } => resolved.clone(),
            PluginSource::Named(name) => self.home.config_dir().join("plugins").join(name),
        };
        let missing = || ManifestError::PluginMissing {
            path: dir.clone(),
            location: entry.location.clone(),
        };
        if !dir.is_dir() {
            return Err(missing());
        }
        let root = dir.canonicalize().map_err(|_| missing())?;
        let (plugin_json, _) = PluginManifest::read(&root, &written, &entry.location)?;
        let name = plugin_json.name.clone();
        let origin = HookOrigin::Plugin {
            plugin: name.clone(),
            location: entry.location.clone(),
        };
        let ignored = |message: String| ManifestError::PluginIgnored {
            plugin: name.clone(),
            message,
            location: entry.location.clone(),
        };
        warnings.extend(plugin_json.ignored.iter().cloned().map(ignored));
        if root.join("hooks.json").exists() {
            warnings.push(ignored(
                "its hooks.json (Agent Plugins 1.1.0, a draft) is not run".to_string(),
            ));
        }
        let digest = crate::plugin::tree_digest(&root).map_err(|error| ManifestError::InvalidPlugin {
            plugin: name.clone(),
            message: format!("could not read its files: {error}"),
            location: entry.location.clone(),
        })?;
        let data = paths.data_dir().join("plugins").join(&name);
        let data_missing = || ManifestError::GrantPathMissing {
            hook: format!("{name}{NAMESPACE_SEPARATOR}mcp"),
            path: data.clone(),
            location: entry.location.clone(),
        };
        // Named here and created when the manifest's components are
        // loaded ([`ResolvedManifest::check_plugins`]): resolving a
        // manifest, which happens before the user approves it, writes
        // nothing.
        let data = crate::fs::resolve_missing(&data).map_err(|_| data_missing())?;

        let components = self.defaults.components();
        let builtin = |hook: &str, component: &str, kinds: Vec<HookKind>, config: toml::Table, grants: Grants| {
            let (source, sha256) = components.pinned(component);
            let config = HookConfig {
                table: config,
                location: entry.location.clone(),
                locations: crate::config::ConfigLocations::default(),
            };
            Ok::<_, ManifestError>(ResolvedHook {
                name: format!("{name}{NAMESPACE_SEPARATOR}{hook}"),
                declared_kinds: kinds,
                kinds: Vec::new(),
                stack: StackName::main(),
                source,
                sha256,
                uses: BTreeMap::new(),
                config: ResolvedConfig::resolve(&config, hook, self.env, self.unset)?,
                grants,
                limits: Limits::default(),
                origin: origin.clone(),
                replaces: false,
                written: WrittenAt::default(),
                settings: BTreeMap::new(),
            })
        };
        let preopen = |host: &Path, mode| Preopen {
            guest: host.to_string_lossy().into_owned(),
            host: host.to_path_buf(),
            mode,
            added: false,
        };
        let text = |path: &Path| toml::Value::String(path.to_string_lossy().into_owned());
        let mut hooks = Vec::new();

        let skills = root.join("skills");
        if entry.skills
            && crate::plugin::has_skills(&root)
            && let Ok(skills) = skills.canonicalize()
            && skills.starts_with(&root)
        {
            let mut config = toml::Table::new();
            config.insert("dirs".to_string(), toml::Value::Array(vec![text(&skills)]));
            let grants = Grants {
                fs: vec![preopen(&skills, FsMode::ReadOnly)],
                ..Grants::default()
            };
            hooks.push((
                "skills".to_string(),
                builtin(
                    "skills",
                    "skills",
                    vec![HookKind::Context, HookKind::Tools],
                    config,
                    grants,
                )?,
            ));
        }

        let mcp = root.join("mcp.json");
        if entry.mcp && mcp.exists() {
            match self.plugin_mcp(&name, &root, &mcp) {
                Err(warning) => warnings.push(warning),
                Ok(0) => {}
                Ok(_) => {
                    let mut process = Vec::new();
                    for program in &entry.permissions.process {
                        process.push(match program.strip_prefix("./") {
                            None => program.clone(),
                            Some(relative) => root
                                .join(relative)
                                .canonicalize()
                                .ok()
                                .filter(|path| path.starts_with(&root) && path.is_file())
                                .map(|path| path.to_string_lossy().into_owned())
                                .ok_or_else(|| ManifestError::PluginProgramOutside {
                                    plugin: name.clone(),
                                    program: program.clone(),
                                    location: entry.location.clone(),
                                })?,
                        });
                    }
                    let mut config = toml::Table::new();
                    config.insert("file".to_string(), text(&mcp));
                    let mut dirs = toml::Table::new();
                    dirs.insert("root".to_string(), text(&root));
                    dirs.insert("data".to_string(), text(&data));
                    config.insert("plugin".to_string(), toml::Value::Table(dirs));
                    let grants = Grants {
                        fs: vec![preopen(&root, FsMode::ReadOnly), preopen(&data, FsMode::ReadWrite)],
                        http: entry.permissions.http.clone(),
                        schemes: entry.permissions.schemes.clone(),
                        env: entry.permissions.env.clone(),
                        process,
                        ..Grants::default()
                    };
                    hooks.push((
                        "mcp".to_string(),
                        builtin("mcp", "mcp", vec![HookKind::Tools], config, grants)?,
                    ));
                }
            }
        }

        let shipped = self.plugin_hooks(&name, &root, &plugin_json, entry, &hooks, warnings);
        for (hook_name, grants) in &entry.hooks {
            if !shipped.iter().any(|(shipped, _)| shipped == hook_name) {
                return Err(ManifestError::UnknownPluginHook {
                    plugin: name.as_str().into(),
                    hook: hook_name.as_str().into(),
                    ships: shipped.iter().map(|(name, _)| name.clone()).collect(),
                    location: grants.location.clone(),
                });
            }
        }
        for (hook_name, hook) in shipped.into_iter() {
            let Some(hook) = hook else { continue };
            let mut resolved = self.resolve_entry(&hook)?;
            resolved.name = format!("{name}{NAMESPACE_SEPARATOR}{hook_name}");
            resolved.origin = origin.clone();
            resolved.written = WrittenAt::default();
            hooks.push((hook_name, resolved));
        }

        let plugin = ResolvedPlugin {
            name,
            source: written,
            root,
            data,
            digest,
            location: entry.location.clone(),
        };
        Ok((plugin, hooks))
    }

    /// How many servers the plugin's `mcp.json` names, or the warning that
    /// leaves it out (AW0321).
    fn plugin_mcp(&self, plugin: &str, root: &Path, mcp: &Path) -> Result<usize, ManifestError> {
        let at_entry = |message: String| ManifestError::PluginMcpInvalid {
            plugin: plugin.to_string(),
            message,
            location: SourceFile::new(mcp, String::new()).location(0..0),
        };
        let inside = mcp
            .canonicalize()
            .ok()
            .filter(|path| path.starts_with(root) && path.is_file());
        if inside.is_none() {
            return Err(at_entry("it is not a file inside the plugin".to_string()));
        }
        let text = std::fs::read_to_string(mcp).map_err(|error| at_entry(error.to_string()))?;
        let file = SourceFile::new(mcp, text);
        crate::plugin::check_mcp(file.text()).map_err(|problem| ManifestError::PluginMcpInvalid {
            plugin: plugin.to_string(),
            message: problem.message,
            location: file.location(problem.span),
        })
    }

    /// The aw hooks the plugin ships, by their name in the plugin, each as
    /// the manifest entry the user's `hooks.<name>` makes of it, or `None`
    /// when it is invalid and left out with a warning (AW0322). The
    /// plugin's entry is a `[[hook]]` table whose `path` is relative to
    /// `<root>/dev.prettysmart.aw/`; the grants it declares are not
    /// applied, only those the manifest gives.
    fn plugin_hooks(
        &self,
        plugin: &str,
        root: &Path,
        plugin_json: &PluginManifest,
        entry: &PluginEntry,
        parts: &[(String, ResolvedHook)],
        warnings: &mut Vec<ManifestError>,
    ) -> Vec<(String, Option<HookEntry>)> {
        let Some(list) = plugin_json
            .extensions
            .get(crate::plugin::EXTENSION)
            .and_then(|extension| extension.get("hooks"))
        else {
            return Vec::new();
        };
        let location = SourceFile::new(root.join("plugin.json"), String::new()).location(0..0);
        let warn = |hook: String, message: String| ManifestError::PluginHookInvalid {
            plugin: plugin.into(),
            hook: hook.into(),
            message: message.into(),
            location: location.clone(),
        };
        let Some(list) = list.as_array() else {
            warnings.push(warn(
                "list".to_string(),
                format!(
                    "`extensions.\"{}\".hooks` must be a list of hook tables",
                    crate::plugin::EXTENSION
                ),
            ));
            return Vec::new();
        };
        let base = root.join(crate::plugin::EXTENSION);
        let mut out: Vec<(String, Option<HookEntry>)> = Vec::new();
        for (index, item) in list.iter().enumerate() {
            let label = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map_or_else(|| format!("number {}", index + 1), |name| format!("`{name}`"));
            match self.plugin_hook(&base, root, item) {
                Err(message) => {
                    warnings.push(warn(label, message));
                    if let Some(name) = item.get("name").and_then(serde_json::Value::as_str) {
                        out.push((name.to_string(), None));
                    }
                }
                Ok(mut hook) => {
                    let taken = parts.iter().any(|(part, _)| *part == hook.name)
                        || out.iter().any(|(name, _)| *name == hook.name);
                    if taken {
                        warnings.push(warn(label, "its name is already used in the plugin".to_string()));
                        continue;
                    }
                    // A hook runs only when the user names it: a plugin
                    // listed for its skills must not bring a gate, an input
                    // or any other hook the manifest does not show.
                    let Some(grants) = entry.hooks.get(&hook.name) else {
                        warnings.push(warn(
                            label,
                            format!(
                                "the manifest does not name it; add `hooks.{} = {{}}` to the plugin's entry to load it",
                                hook.name
                            ),
                        ));
                        out.push((hook.name.clone(), None));
                        continue;
                    };
                    hook.permissions = grants.permissions.clone();
                    if let Some(config) = &grants.config {
                        for (key, value) in &config.table {
                            hook.config.table.insert(key.clone(), value.clone());
                        }
                        hook.config.location = config.location.clone();
                        hook.config.locations = config.locations.clone();
                    }
                    hook.location = grants.location.clone();
                    out.push((hook.name.clone(), Some(hook)));
                }
            }
        }
        out
    }

    /// One of the plugin's aw hook entries, as a `[[hook]]` entry pinned
    /// to the digest of its file, or what is wrong with it.
    fn plugin_hook(&self, base: &Path, root: &Path, item: &serde_json::Value) -> Result<HookEntry, String> {
        let hook: toml::Value = serde_json::from_value(item.clone()).map_err(|error| error.to_string())?;
        if hook.get("config").is_some_and(reads_env) {
            return Err(
                "its `config` reads an environment variable; only the manifest's `hooks.<name>.config` may".to_string(),
            );
        }
        if hook.get("source").is_some() {
            return Err("only `path` is supported for a plugin's hook, inside the plugin".to_string());
        }
        let mut aw = toml::Table::new();
        aw.insert("manifest".to_string(), toml::Value::Integer(1));
        aw.insert("defaults".to_string(), toml::Value::Boolean(false));
        let mut table = toml::Table::new();
        table.insert("aw".to_string(), toml::Value::Table(aw));
        table.insert("hook".to_string(), toml::Value::Array(vec![hook]));
        let text = toml::to_string(&table).map_err(|error| error.to_string())?;
        let parsed =
            Manifest::parse(SourceFile::new(base.join("plugin.toml"), text)).map_err(|error| error.to_string())?;
        let mut hook = parsed
            .hooks
            .into_iter()
            .next()
            .ok_or_else(|| "it is not a hook table".to_string())?;
        let SourceRef::Path { resolved, .. } = &hook.source else {
            return Err("only `path` is supported for a plugin's hook".to_string());
        };
        let file = resolved
            .canonicalize()
            .ok()
            .filter(|file| file.starts_with(root) && file.is_file())
            .ok_or_else(|| format!("`{}` is not a file inside the plugin", hook.source.written()))?;
        let bytes = std::fs::read(&file).map_err(|error| error.to_string())?;
        hook.sha256 = Some(Digest::of(&bytes));
        // Limits, like grants, are the user's to raise.
        hook.limits = crate::manifest::LimitOverrides::default();
        // Which stack it joins and which stacks it calls decide what it can
        // reach (a lenient gate stack, say): not the plugin's to choose.
        hook.stack = StackName::main();
        hook.stack_location = None;
        hook.uses = BTreeMap::new();
        hook.uses_location = None;
        // Its config is in no file the user wrote.
        hook.config.locations = crate::config::ConfigLocations::default();
        Ok(hook)
    }
}

/// Whether `value` holds a `{ env = "NAME" }` reference at any depth.
fn reads_env(value: &toml::Value) -> bool {
    match value {
        toml::Value::Table(table) => table.contains_key("env") || table.values().any(reads_env),
        toml::Value::Array(items) => items.iter().any(reads_env),
        _ => false,
    }
}

fn from_default(default: &DefaultHook) -> ResolvedHook {
    ResolvedHook {
        name: default.name.clone(),
        declared_kinds: Vec::new(),
        kinds: Vec::new(),
        stack: StackName::main(),
        source: default.source.clone(),
        sha256: default.sha256,
        uses: BTreeMap::new(),
        config: ResolvedConfig::default(),
        grants: Grants {
            terminal: default.terminal,
            ..Grants::default()
        },
        limits: Limits::default(),
        origin: HookOrigin::Default,
        replaces: false,
        written: WrittenAt::default(),
        settings: BTreeMap::new(),
    }
}

/// Returns the index of the one driver.
fn check_one_driver(hooks: &[ResolvedHook], path: &Path) -> Result<usize, ManifestError> {
    let mut drivers = hooks
        .iter()
        .enumerate()
        .filter(|(_, hook)| hook.joins(HookKind::Driver));
    let (index, first) = drivers.next().ok_or_else(|| ManifestError::NoDriver {
        path: path.to_path_buf(),
    })?;
    match drivers.next() {
        Some((_, second)) => Err(ManifestError::MultipleDrivers {
            first: first.name.clone(),
            second: second.name.clone(),
            location: second.location().or(first.location()).cloned(),
        }),
        None => Ok(index),
    }
}

fn check_uses(hooks: &[ResolvedHook]) -> Result<(), ManifestError> {
    for entry in hooks {
        for (kind, stack) in &entry.uses {
            let exists = hooks.iter().any(|hook| hook.joins(*kind) && &hook.stack == stack);
            if let (false, Some(location)) = (exists, &entry.written.uses) {
                return Err(ManifestError::UnknownStack {
                    hook: entry.name.clone(),
                    kind: *kind,
                    stack: stack.to_string(),
                    location: location.clone(),
                });
            }
        }
    }
    Ok(())
}

/// The names of the hooks `manifest` runs, merged over `defaults` as
/// [`ResolvedManifest`] merges them but without resolving their config or
/// grants: how `aw add` checks a new entry's name against every layer.
pub fn merged_names(manifest: &Manifest, defaults: &Defaults) -> Result<Vec<String>, ManifestError> {
    let mut layers = Vec::new();
    if manifest.defaults {
        layers.push(Layer::defaults(
            defaults.hooks().iter().map(|default| (default.name.clone(), ())),
        ));
    }
    let entries = manifest
        .hooks
        .iter()
        .map(|entry| LayerHook {
            name: entry.name.clone(),
            replace: entry.replace,
            location: Some(entry.location.clone()),
            value: (),
        })
        .collect();
    layers.push(Layer::user(UserLayer::Manifest, entries, manifest.remove.clone()));
    Ok(merge(layers)?.into_iter().map(|merged| merged.name).collect())
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;
    use crate::source::SourceFile;

    struct Fixture {
        dir: tempfile::TempDir,
        env: ProcessEnv,
        home: AwHome,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let env = ProcessEnv::new(dir.path()).with_var("AW_HOME", dir.path().join("home").to_str().unwrap());
            let home = AwHome::resolve(&env).unwrap();
            Self { dir, env, home }
        }

        fn resolve(&self, hooks: &str, defaults: Defaults) -> Result<ResolvedManifest, ManifestError> {
            let text = format!("[aw]\nmanifest = 1\n{hooks}");
            let manifest = Manifest::parse(SourceFile::new(self.dir.path().join("aw.toml"), text)).unwrap();
            bind(
                ResolvedManifest::builder(manifest, &self.env, &self.home)
                    .defaults(defaults)
                    .build()?,
            )
        }
    }

    /// Binds each hook to its declared kinds, or a default to the kind it
    /// is named after, as if its component exported them.
    fn bind(mut resolved: ResolvedManifest) -> Result<ResolvedManifest, ManifestError> {
        let kinds = resolved
            .hooks()
            .iter()
            .map(|hook| {
                let kinds = match hook.declared_kinds.as_slice() {
                    [] => hook.name.parse().map(|kind| vec![kind]).unwrap_or_default(),
                    declared => declared.to_vec(),
                };
                (hook.name.clone(), kinds)
            })
            .collect();
        resolved.bind_kinds(&kinds)?;
        Ok(resolved)
    }

    fn hook(name: &str, kind: &str) -> String {
        format!("[[hook]]\nname = \"{name}\"\nkind = \"{kind}\"\npath = \"{name}.wasm\"\n")
    }

    fn default(name: &str) -> DefaultHook {
        DefaultHook {
            name: name.into(),
            source: SourceRef::path(format!("/defaults/{name}.wasm"), Path::new("/")),
            sha256: None,
            terminal: name == "context",
        }
    }

    fn defaults() -> Defaults {
        Defaults::new(vec![default("driver"), default("context"), default("gate")])
    }

    fn names(resolved: &ResolvedManifest) -> Vec<&str> {
        resolved.hooks().iter().map(|hook| hook.name.as_str()).collect()
    }

    #[test]
    fn manifest_entries_stack_above_defaults() {
        let f = Fixture::new();
        let resolved = f
            .resolve(
                &format!("{}{}", hook("outer", "context"), hook("model", "model")),
                defaults(),
            )
            .unwrap();
        assert_eq!(names(&resolved), ["outer", "model", "driver", "context", "gate"]);
        let main = StackName::main();
        let contexts: Vec<_> = resolved
            .stack(HookKind::Context, &main)
            .map(|h| h.name.as_str())
            .collect();
        assert_eq!(contexts, ["outer", "context"]);
        assert_eq!(resolved.driver().unwrap().origin, HookOrigin::Default);
    }

    #[test]
    fn replace_true_replaces_a_default_in_place() {
        let f = Fixture::new();
        let replacing = format!("{}replace = true\n", hook("context", "context"));
        let resolved = f
            .resolve(&format!("{replacing}{}", hook("outer", "context")), defaults())
            .unwrap();
        assert_eq!(names(&resolved), ["outer", "driver", "context", "gate"]);
        let context = resolved.hook("context").unwrap();
        assert!(matches!(context.origin, HookOrigin::Manifest(_)));
        assert_eq!(context.source, SourceRef::path("context.wasm", f.dir.path()));
        assert!(!context.grants.terminal, "a replacement has its own grants only");
        let kept = f.resolve(&hook("outer", "context"), defaults()).unwrap();
        assert!(kept.hook("context").unwrap().grants.terminal);
        assert!(!kept.hook("gate").unwrap().grants.terminal);
        let granted = format!("{replacing}permissions = {{ terminal = true }}\n");
        let resolved = f.resolve(&granted, defaults()).unwrap();
        assert!(resolved.hook("context").unwrap().grants.terminal);
    }

    #[test]
    fn a_default_name_without_replace_is_an_error() {
        let f = Fixture::new();
        match f.resolve(&hook("gate", "gate"), defaults()) {
            Err(ManifestError::NameTaken { name, below, location }) => {
                assert_eq!((name.as_str(), below.as_str()), ("gate", "a default hook"));
                assert_eq!(location.unwrap().line, 3);
            }
            other => panic!("unexpected {other:?}"),
        }
        let replacing_nothing = format!("{}replace = true\n", hook("gaet", "gate"));
        assert!(matches!(
            f.resolve(&replacing_nothing, defaults()),
            Err(ManifestError::NotBelow { field: "replace", .. })
        ));
    }

    #[test]
    fn remove_drops_default_hooks() {
        let f = Fixture::new();
        let text = format!("[aw]\nmanifest = 1\nremove = [\"gate\"]\n{}", hook("mine", "context"));
        let manifest = Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text)).unwrap();
        let resolved = ResolvedManifest::builder(manifest, &f.env, &f.home)
            .defaults(defaults())
            .build()
            .unwrap();
        assert_eq!(names(&resolved), ["mine", "driver", "context"]);

        let text = "[aw]\nmanifest = 1\ndefaults = false\nremove = [\"gate\"]\n";
        let manifest = Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text)).unwrap();
        match ResolvedManifest::builder(manifest, &f.env, &f.home)
            .defaults(defaults())
            .build()
        {
            Err(ManifestError::NotBelow { field, location, .. }) => {
                assert_eq!(field, "remove");
                assert_eq!(location.unwrap().line, 4);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn defaults_false_drops_them() {
        let f = Fixture::new();
        let text = format!("[aw]\nmanifest = 1\ndefaults = false\n{}", hook("mine", "driver"));
        let manifest = Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text)).unwrap();
        let resolved = ResolvedManifest::builder(manifest, &f.env, &f.home)
            .defaults(defaults())
            .build()
            .unwrap();
        assert_eq!(names(&resolved), ["mine"]);
    }

    #[test]
    fn exactly_one_driver() {
        let f = Fixture::new();
        assert!(matches!(
            f.resolve(&hook("model", "model"), Defaults::default()),
            Err(ManifestError::NoDriver { .. })
        ));
        match f.resolve(&hook("mine", "driver"), defaults()) {
            Err(ManifestError::MultipleDrivers {
                first,
                second,
                location,
            }) => {
                assert_eq!((first.as_str(), second.as_str()), ("mine", "driver"));
                assert_eq!(location.unwrap().line, 3);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn harness_manifests_may_leave_out_the_driver() {
        let f = Fixture::new();
        let resolve = |hooks: &str| {
            let text = format!("[aw]\nmanifest = 1\n{hooks}");
            let manifest = Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text)).unwrap();
            bind(
                ResolvedManifest::builder(manifest, &f.env, &f.home)
                    .defaults(Defaults::default())
                    .without_driver()
                    .build()?,
            )
        };
        assert!(resolve(&hook("model", "model")).unwrap().driver().is_none());
        assert!(matches!(
            resolve(&format!("{}{}", hook("one", "driver"), hook("two", "driver"))),
            Err(ManifestError::MultipleDrivers { .. })
        ));
    }

    #[test]
    fn one_hook_joins_every_kind_it_is_bound_to() {
        let f = Fixture::new();
        let text = format!(
            "[aw]\nmanifest = 1\n{}[[hook]]\nname = \"ui\"\npath = \"ui.wasm\"\nstack = \"quiet\"\n",
            hook("outer", "output")
        );
        let manifest = Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text)).unwrap();
        let mut resolved = ResolvedManifest::builder(manifest, &f.env, &f.home)
            .defaults(defaults())
            .build()
            .unwrap();
        assert!(!resolved.is_bound());
        assert!(resolved.driver().is_none());
        assert_eq!(resolved.hook("ui").unwrap().declared_kinds, []);
        let kinds = BTreeMap::from([
            ("outer".to_string(), vec![HookKind::Output]),
            ("ui".to_string(), vec![HookKind::Prompt, HookKind::Output]),
            ("driver".to_string(), vec![HookKind::Driver]),
        ]);
        resolved.bind_kinds(&kinds).unwrap();
        let ui = resolved.hook("ui").unwrap();
        assert_eq!(ui.kinds, [HookKind::Prompt, HookKind::Output]);
        assert_eq!(ui.kinds_text(), "prompt, output");
        let quiet = StackName::from_str("quiet").unwrap();
        let in_stack = |kind| -> Vec<String> { resolved.stack(kind, &quiet).map(|h| h.name.clone()).collect() };
        assert_eq!(in_stack(HookKind::Output), ["ui"]);
        assert_eq!(in_stack(HookKind::Prompt), ["ui"]);
        assert_eq!(resolved.driver().unwrap().name, "driver");
        assert!(resolved.hook("context").unwrap().kinds.is_empty());
    }

    #[test]
    fn a_hook_bound_as_the_driver_has_no_stack() {
        let f = Fixture::new();
        let text =
            "[aw]\nmanifest = 1\ndefaults = false\n[[hook]]\nname = \"loop\"\npath = \"loop.wasm\"\nstack = \"x\"\n";
        let manifest = Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text)).unwrap();
        let mut resolved = ResolvedManifest::builder(manifest, &f.env, &f.home).build().unwrap();
        let kinds = BTreeMap::from([("loop".to_string(), vec![HookKind::Driver, HookKind::Output])]);
        match resolved.bind_kinds(&kinds) {
            Err(ManifestError::DriverStack { hook, location }) => {
                assert_eq!(hook, "loop");
                assert_eq!(location.line, 7);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn uses_must_name_an_existing_stack() {
        let f = Fixture::new();
        let cheap = format!("{}stack = \"cheap\"\n", hook("local", "model"));
        let compact = format!("{}uses = {{ model = \"cheap\" }}\n", hook("compact", "context"));
        let resolved = f
            .resolve(
                &format!("{}{cheap}{compact}", hook("driver", "driver")),
                Defaults::default(),
            )
            .unwrap();
        let compact = resolved.hook("compact").unwrap();
        assert_eq!(compact.uses[&HookKind::Model].as_str(), "cheap");

        let wrong = format!("{}uses = {{ model = \"fast\" }}\n", hook("compact", "context"));
        match f.resolve(&format!("{}{wrong}", hook("driver", "driver")), Defaults::default()) {
            Err(ManifestError::UnknownStack {
                hook,
                kind,
                stack,
                location,
            }) => {
                assert_eq!(
                    (hook.as_str(), kind, stack.as_str()),
                    ("compact", HookKind::Model, "fast")
                );
                assert_eq!(location.line, 11);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_file_named_by_a_hook_that_starts_programs_is_referenced() {
        let f = Fixture::new();
        std::fs::create_dir(f.dir.path().join("data")).unwrap();
        let dir = f.dir.path().canonicalize().unwrap();
        let fs =
            "permissions.fs = [{ host = \"{cwd}\", guest = \"/work\" }, { host = \"data\", guest = \"/work/data\" }]\n";
        let mcp = |name: &str, file: &str, process: &str| {
            format!(
                "{}config.file = {file}\n{fs}permissions.process = [{process}]\n",
                hook(name, "tools")
            )
        };
        let text = [
            hook("driver", "driver"),
            mcp("relative", "\".mcp.json\"", "\"npx\""),
            mcp("absolute", "\"/work/conf/mcp.json\"", "\"npx\""),
            mcp("nested", "\"/work/data/mcp.json\"", "\"npx\""),
            mcp("grant-itself", "\"/work\"", "\"npx\""),
            mcp("outside", "\"/etc/mcp.json\"", "\"npx\""),
            mcp("near-miss", "\"/workshop/mcp.json\"", "\"npx\""),
            mcp("dots", "\"../mcp.json\"", "\"npx\""),
            mcp("empty", "\"\"", "\"npx\""),
            mcp("no-process", "\".mcp.json\"", ""),
            mcp("not-a-string", "3", "\"npx\""),
            format!(
                "{}config.file = \"mcp.json\"\npermissions.process = [\"npx\"]\n",
                hook("no-fs", "tools")
            ),
        ]
        .concat();
        let resolved = f.resolve(&text, Defaults::default()).unwrap();
        let files: Vec<(String, Option<PathBuf>)> = resolved
            .referenced_files()
            .into_iter()
            .map(|file| (file.hook, file.host))
            .collect();
        let at = |hook: &str, host: Option<PathBuf>| (hook.to_string(), host);
        assert_eq!(
            files,
            [
                at("relative", Some(dir.join(".mcp.json"))),
                at("absolute", Some(dir.join("conf/mcp.json"))),
                at("nested", Some(dir.join("data/mcp.json"))),
                at("grant-itself", Some(dir.clone())),
                at("outside", None),
                at("near-miss", None),
                at("dots", None),
                at("empty", None),
                at("no-fs", None),
            ],
            "only hooks with a process grant and a string `file`"
        );
    }

    #[test]
    fn grants_resolve_cwd_and_relative_paths() {
        let f = Fixture::new();
        std::fs::create_dir(f.dir.path().join("data")).unwrap();
        let tools = format!(
            "{}permissions.fs = [{{ host = \"{{cwd}}\", guest = \"/work\", mode = \"rw\" }}, {{ host = \"data\", guest = \"/data\" }}]\n",
            hook("fs", "tools")
        );
        let resolved = f
            .resolve(&format!("{}{tools}", hook("driver", "driver")), Defaults::default())
            .unwrap();
        let fs = &resolved.hook("fs").unwrap().grants.fs;
        let dir = f.dir.path().canonicalize().unwrap();
        assert_eq!(fs[0].host, dir);
        assert_eq!(fs[0].guest, "/work");
        assert_eq!(fs[0].mode, FsMode::ReadWrite);
        assert_eq!(fs[1].host, dir.join("data"));
        assert_eq!(fs[1].guest, "/data");
        assert_eq!(fs[1].mode, FsMode::ReadOnly);

        let missing = format!(
            "{}permissions.fs = [{{ host = \"nope\", guest = \"/n\" }}]\n",
            hook("fs", "tools")
        );
        assert!(matches!(
            f.resolve(&format!("{}{missing}", hook("driver", "driver")), Defaults::default()),
            Err(ManifestError::GrantPathMissing { .. })
        ));
    }

    #[test]
    fn home_in_a_grant_is_the_users_home_directory() {
        let mut f = Fixture::new();
        let user = f.dir.path().join("user");
        std::fs::create_dir_all(user.join(".agents/skills")).unwrap();
        let tools = format!(
            "{}permissions.fs = [{{ host = \"{{home}}/.agents/skills\" }}]\n",
            hook("skills", "tools")
        );
        let manifest = format!("{}{tools}", hook("driver", "driver"));
        assert!(matches!(
            f.resolve(&manifest, Defaults::default()),
            Err(ManifestError::NoHomeForGrant { .. })
        ));
        f.env = f.env.clone().with_home_dir(&user);
        let resolved = f.resolve(&manifest, Defaults::default()).unwrap();
        let fs = &resolved.hook("skills").unwrap().grants.fs;
        assert_eq!(fs[0].host, user.join(".agents/skills").canonicalize().unwrap());
    }

    #[test]
    fn grants_without_a_guest_path_are_seen_at_their_host_path() {
        let f = Fixture::new();
        std::fs::create_dir(f.dir.path().join("data")).unwrap();
        let tools = format!(
            "{}permissions.fs = [{{ host = \"{{cwd}}\", mode = \"rw\" }}, {{ host = \"data/../data\" }}]\n",
            hook("fs", "tools")
        );
        let resolved = f
            .resolve(&format!("{}{tools}", hook("driver", "driver")), Defaults::default())
            .unwrap();
        let fs = &resolved.hook("fs").unwrap().grants.fs;
        let dir = f.dir.path().canonicalize().unwrap();
        assert_eq!(fs[0].host, dir);
        assert_eq!(fs[0].guest, dir.to_str().unwrap());
        assert_eq!(fs[1].host, dir.join("data"));
        assert_eq!(fs[1].guest, dir.join("data").to_str().unwrap(), "`..` is resolved");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_grant_is_seen_at_the_path_it_resolves_to() {
        let f = Fixture::new();
        std::fs::create_dir(f.dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink(f.dir.path().join("real"), f.dir.path().join("link")).unwrap();
        let tools = format!("{}permissions.fs = [{{ host = \"link\" }}]\n", hook("fs", "tools"));
        let resolved = f
            .resolve(&format!("{}{tools}", hook("driver", "driver")), Defaults::default())
            .unwrap();
        let real = f.dir.path().canonicalize().unwrap().join("real");
        let preopen = &resolved.hook("fs").unwrap().grants.fs[0];
        assert_eq!(preopen.host, real);
        assert_eq!(preopen.guest, real.to_str().unwrap(), "what `pwd` prints there");
    }

    #[test]
    fn two_grants_at_one_guest_path_are_an_error() {
        let f = Fixture::new();
        std::fs::create_dir(f.dir.path().join("data")).unwrap();
        for grants in [
            r#"{ host = "{cwd}", guest = "/work" }, { host = "data", guest = "/work" }"#,
            r#"{ host = "{cwd}" }, { host = "." }"#,
        ] {
            let tools = format!("{}permissions.fs = [{grants}]\n", hook("fs", "tools"));
            match f.resolve(&format!("{}{tools}", hook("driver", "driver")), Defaults::default()) {
                Err(ManifestError::DuplicateGuestPath { hook, location, .. }) => {
                    assert_eq!(hook, "fs");
                    assert!(location.line > 0);
                }
                other => panic!("{grants}: unexpected {other:?}"),
            }
        }
    }

    /// A working directory with `data` in it, and beside it `a` and `b`.
    struct Dirs {
        _dir: tempfile::TempDir,
        root: PathBuf,
        f: Fixture,
    }

    impl Dirs {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            for name in ["work/data", "a", "b"] {
                std::fs::create_dir_all(root.join(name)).unwrap();
            }
            let mut f = Fixture::new();
            f.env = ProcessEnv::new(root.join("work")).with_var("AW_HOME", root.join("home").to_string_lossy());
            f.home = AwHome::resolve(&f.env).unwrap();
            Self { _dir: dir, root, f }
        }

        /// The driver, `hooks`, resolved with `--add-dir` for each of `dirs`.
        fn resolve(&self, hooks: &str, dirs: &[&str]) -> Result<ResolvedManifest, ManifestError> {
            let text = format!("[aw]\nmanifest = 1\n{}{hooks}", hook("driver", "driver"));
            let manifest = Manifest::parse(SourceFile::new(self.f.dir.path().join("aw.toml"), text)).unwrap();
            let dirs = AddedDirs::resolve(dirs, &self.f.env)?;
            bind(
                ResolvedManifest::builder(manifest, &self.f.env, &self.f.home)
                    .defaults(Defaults::default())
                    .add_dirs(dirs)
                    .build()?,
            )
        }

        /// The directories, modes and guest paths of a hook granted `fs`:
        /// each host path relative to the root.
        fn fs(&self, fs: &str, dirs: &[&str]) -> Vec<(String, FsMode)> {
            let resolved = self.resolve(&fs_hook(fs), dirs).unwrap();
            resolved
                .hook("fs")
                .unwrap()
                .grants
                .fs
                .iter()
                .map(|preopen| {
                    let host = preopen.host.strip_prefix(&self.root).unwrap();
                    (host.to_str().unwrap().to_string(), preopen.mode)
                })
                .collect()
        }
    }

    fn fs_hook(fs: &str) -> String {
        format!("{}permissions.fs = [{fs}]\n", hook("fs", "tools"))
    }

    #[test]
    fn added_directories_are_granted_after_every_other_grant_at_their_own_paths() {
        use FsMode::{ReadOnly, ReadWrite};
        let dirs = Dirs::new();
        let at = |host: &str, mode| (host.to_string(), mode);
        // Written first, and still last: a flag never moves the directory
        // that relative paths and programs start in.
        let fs = r#"{ host = "{add-dir}", mode = "rw" }, { host = "{cwd}" }, { host = "{cwd}/data" }"#;
        let own = [at("work", ReadOnly), at("work/data", ReadOnly)];
        assert_eq!(dirs.fs(fs, &[]), own, "none is no error");
        let with = |more: &[(String, FsMode)]| [&own[..], more].concat();
        assert_eq!(dirs.fs(fs, &["../a"]), with(&[at("a", ReadWrite)]));
        assert_eq!(
            dirs.fs(fs, &["../b", "../a", "../b"]),
            with(&[at("b", ReadWrite), at("a", ReadWrite)]),
            "each once, in the order given"
        );
        assert_eq!(
            dirs.fs(r#"{ host = "{add-dir}" }"#, &["../a", "../b"]),
            [at("a", ReadOnly), at("b", ReadOnly)],
            "the entry's mode holds for every one, and `ro` is the default"
        );

        let resolved = dirs.resolve(&fs_hook(fs), &["../a"]).unwrap();
        let grants = &resolved.hook("fs").unwrap().grants;
        assert_eq!(grants.add_dirs, Some(ReadWrite));
        assert_eq!(
            grants.fs[2],
            Preopen {
                host: dirs.root.join("a"),
                guest: dirs.root.join("a").to_str().unwrap().to_string(),
                mode: ReadWrite,
                added: true
            }
        );
        assert!(!grants.fs[0].added && !grants.fs[1].added);
        assert!(resolved.takes_added_dirs());
    }

    #[test]
    fn a_hook_without_the_entry_gets_nothing_from_the_flag() {
        let dirs = Dirs::new();
        let hooks = format!(
            "{}{}",
            fs_hook(r#"{ host = "{cwd}", mode = "rw" }"#),
            hook("other", "tools")
        );
        let resolved = dirs.resolve(&hooks, &["../a"]).unwrap();
        assert!(!resolved.takes_added_dirs());
        for (with, without) in resolved.hooks().iter().zip(dirs.resolve(&hooks, &[]).unwrap().hooks()) {
            assert_eq!(with.grants, without.grants, "{}", with.name);
        }
        // Not when another hook of the manifest has it, either.
        let hooks = format!(
            "{hooks}{}permissions.fs = [{{ host = \"{{add-dir}}\" }}]\n",
            hook("reader", "tools")
        );
        let resolved = dirs.resolve(&hooks, &["../a"]).unwrap();
        assert!(resolved.takes_added_dirs());
        assert_eq!(resolved.hook("fs").unwrap().grants.fs.len(), 1);
        assert!(resolved.hook("other").unwrap().grants.fs.is_empty());
        assert_eq!(resolved.hook("reader").unwrap().grants.fs.len(), 1);
    }

    #[test]
    fn a_directory_the_hook_already_has_keeps_the_grant_the_manifest_names() {
        use FsMode::{ReadOnly, ReadWrite};
        let dirs = Dirs::new();
        for (cwd, mode) in [("ro", ReadOnly), ("rw", ReadWrite)] {
            for opt_in in ["ro", "rw"] {
                // Also when the hook sees it at another path.
                for guest in ["", r#", guest = "/work""#] {
                    let fs = format!(
                        r#"{{ host = "{{add-dir}}", mode = "{opt_in}" }}, {{ host = "{{cwd}}", mode = "{cwd}"{guest} }}"#
                    );
                    assert_eq!(
                        dirs.fs(&fs, &[".", "../work", "data/.."]),
                        [("work".to_string(), mode)],
                        "{fs}"
                    );
                }
            }
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dirs.root.join("work"), dirs.root.join("link")).unwrap();
            let fs = r#"{ host = "{cwd}" }, { host = "{add-dir}", mode = "rw" }"#;
            assert_eq!(dirs.fs(fs, &["../link"]), [("work".to_string(), ReadOnly)]);
        }
    }

    #[test]
    fn an_added_directory_never_takes_the_guest_path_of_another() {
        let dirs = Dirs::new();
        let a = dirs.root.join("a");
        let fs = fs_hook(&format!(
            r#"{{ host = "{{cwd}}", guest = "{}" }}, {{ host = "{{add-dir}}", mode = "rw" }}"#,
            a.display()
        ));
        dirs.resolve(&fs, &["../b"]).unwrap();
        assert!(matches!(
            dirs.resolve(&fs, &["../a"]),
            Err(ManifestError::DuplicateGuestPath { guest, .. }) if guest == a.to_str().unwrap()
        ));
    }

    #[test]
    fn an_added_directory_that_is_gone_is_an_error_naming_the_flag() {
        let dirs = Dirs::new();
        let fs = fs_hook(r#"{ host = "{add-dir}" }"#);
        for missing in ["../nope", "../work/aw.toml", ""] {
            let error = dirs.resolve(&fs, &["../a", missing]).unwrap_err();
            assert!(matches!(&error, ManifestError::AddedDirMissing { .. }), "{error:?}");
        }
        // Removed after the list was made, as for a reload.
        let given = AddedDirs::resolve(["../a"], &dirs.f.env).unwrap();
        std::fs::remove_dir(dirs.root.join("a")).unwrap();
        let manifest = Manifest::parse(SourceFile::new(
            dirs.f.dir.path().join("aw.toml"),
            format!("[aw]\nmanifest = 1\n{fs}"),
        ))
        .unwrap();
        let error = ResolvedManifest::builder(manifest, &dirs.f.env, &dirs.f.home)
            .add_dirs(given)
            .build()
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "--add-dir {} is not a directory that exists",
                dirs.root.join("a").display()
            )
        );
    }

    #[test]
    fn only_a_plugins_manifest_entry_opts_in_never_the_plugin() {
        let dirs = Dirs::new();
        write_plugin(
            &dirs.f,
            "p",
            r#", "extensions": {"dev.prettysmart.aw": {"hooks": [{"name": "lint", "kind": "tools", "path": "lint.wasm", "permissions": {"fs": [{"host": "{add-dir}", "mode": "rw"}]}}]}}"#,
        );
        let plugin = "[[plugin]]\npath = \"plugins/p\"\npermissions = { process = [\"npx\"] }\n";
        let resolved = dirs
            .resolve(&format!("{plugin}hooks = {{ lint = {{}} }}\n"), &["../a"])
            .unwrap();
        assert!(resolved.hook("p:lint").is_some(), "{:?}", resolved.warnings());
        assert!(!resolved.takes_added_dirs(), "what the plugin declares grants nothing");
        assert!(
            resolved.hooks().iter().all(|hook| hook
                .grants
                .fs
                .iter()
                .all(|preopen| preopen.host != dirs.root.join("a"))),
            "none of its parts gets the directory"
        );
        let resolved = dirs
            .resolve(
                &format!(
                    "{plugin}hooks = {{ lint = {{ permissions = {{ fs = [{{ host = \"{{add-dir}}\" }}] }} }} }}\n"
                ),
                &["../a"],
            )
            .unwrap();
        let grants = &resolved.hook("p:lint").unwrap().grants;
        assert_eq!(
            grants.add_dirs,
            Some(FsMode::ReadOnly),
            "the user's mode, not the plugin's"
        );
        assert_eq!(grants.fs[0].host, dirs.root.join("a"));
        assert_eq!(grants.fs[0].mode, FsMode::ReadOnly);
    }

    #[test]
    fn only_utf8_absolute_paths_can_be_guest_paths() {
        assert_eq!(guest_path(Path::new("/home/me/proj")).as_deref(), Some("/home/me/proj"));
        let error = |path: &Path| {
            ManifestError::GrantGuestPath {
                path: path.to_path_buf(),
                hook: "fs".into(),
                location: SourceFile::new("/m/aw.toml", String::new()).location(0..0),
            }
            .to_string()
        };
        let windows = Path::new("C:\\Users\\me");
        assert_eq!(guest_path(windows), None);
        assert!(error(windows).contains("does not start with `/`"), "{}", error(windows));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let path = Path::new(std::ffi::OsStr::from_bytes(b"/home/\xff"));
            assert_eq!(guest_path(path), None);
            assert!(error(path).contains("not UTF-8"), "{}", error(path));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_grant_whose_path_is_not_utf8_needs_a_guest_path() {
        use std::os::unix::ffi::OsStrExt;
        let f = Fixture::new();
        let name = std::ffi::OsStr::from_bytes(b"d\xff");
        if std::fs::create_dir(f.dir.path().join(name)).is_err() {
            return; // A file system that refuses such names cannot have one granted.
        }
        // A manifest is UTF-8, so only a symbolic link can name such a
        // directory.
        std::os::unix::fs::symlink(f.dir.path().join(name), f.dir.path().join("link")).unwrap();
        let tools = format!("{}permissions.fs = [{{ host = \"link\" }}]\n", hook("fs", "tools"));
        let error = f
            .resolve(&format!("{}{tools}", hook("driver", "driver")), Defaults::default())
            .unwrap_err();
        assert!(matches!(error, ManifestError::GrantGuestPath { .. }), "{error:?}");
        assert!(error.to_string().contains("not UTF-8"), "{error}");
    }

    #[test]
    fn limits_default_and_override() {
        let f = Fixture::new();
        let limited = format!("{}limits = {{ memory_mb = 16 }}\n", hook("tools", "tools"));
        let resolved = f
            .resolve(&format!("{}{limited}", hook("driver", "driver")), Defaults::default())
            .unwrap();
        assert_eq!(resolved.hook("driver").unwrap().limits, Limits::default());
        let tools = resolved.hook("tools").unwrap().limits;
        assert_eq!((tools.memory_mb, tools.call_timeout_ms), (16, DEFAULT_CALL_TIMEOUT_MS));
    }

    #[test]
    fn secrets_are_resolved_per_hook() {
        let f = Fixture::new();
        let model = format!("{}config = {{ key = {{ env = \"KEY\" }} }}\n", hook("model", "model"));
        let text = format!("{}{model}", hook("driver", "driver"));
        assert!(matches!(
            f.resolve(&text, Defaults::default()),
            Err(ManifestError::MissingSecret { .. })
        ));
        let manifest = Manifest::parse(SourceFile::new(
            f.dir.path().join("aw.toml"),
            format!("[aw]\nmanifest = 1\n{text}"),
        ))
        .unwrap();
        let env = f.env.clone().with_var("KEY", "k");
        let resolved = ResolvedManifest::builder(manifest, &env, &f.home)
            .defaults(Defaults::default())
            .build()
            .unwrap();
        assert_eq!(resolved.hook("model").unwrap().config.get("key"), Some("k"));
        assert_eq!(resolved.hook("driver").unwrap().config.get("key"), None);
    }

    #[test]
    fn reported_unset_variables_are_listed_by_hook_with_their_location() {
        let f = Fixture::new();
        let with = |name: &str, kind: &str, var: &str| {
            format!(
                "{}config = {{ headers = {{ x = {{ env = \"{var}\" }} }} }}\n",
                hook(name, kind)
            )
        };
        let plugin = write_plugin(
            &f,
            "p",
            r#","extensions": {"dev.prettysmart.aw": {"hooks": [
                {"name": "lint", "path": "lint.wasm"}, {"name": "gone", "path": "lint.wasm"}
            ]}}"#,
        );
        let base = plugin.join("dev.prettysmart.aw");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("lint.wasm"), b"").unwrap();
        // `p:gone` is removed by a later layer, so it does not run.
        let text = format!(
            "[aw]\nmanifest = 1\nremove = [\"p:gone\"]\n{}{}{}[[plugin]]\npath = \"{}\"\nskills = false\nmcp = false\nhooks.lint.config.key = {{ env = \"LINT_KEY\" }}\nhooks.gone.config.key = {{ env = \"GONE_KEY\" }}\n",
            hook("driver", "driver"),
            with("model", "model", "KEY"),
            with("other", "tools", "SET"),
            plugin.display(),
        );
        let env = f.env.clone().with_var("SET", "s");
        let manifest = || Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text.clone())).unwrap();
        let resolved = ResolvedManifest::builder(manifest(), &env, &f.home)
            .defaults(Defaults::default())
            .unset_variables(UnsetVariables::Reported)
            .build()
            .unwrap();
        let unset = resolved.unset();
        let listed: Vec<String> = unset
            .iter()
            .map(|unset| format!("{} {} {}", unset.hook, unset.path, unset.var))
            .collect();
        assert_eq!(listed, ["model headers.x KEY", "p:lint key LINT_KEY"]);
        assert_eq!(unset[0].location.line, 12);
        // It cannot be made a session of; Required stops at once.
        for error in [
            resolved.require_variables().unwrap_err(),
            ResolvedManifest::builder(manifest(), &env, &f.home)
                .defaults(Defaults::default())
                .build()
                .unwrap_err(),
        ] {
            assert!(matches!(error, ManifestError::MissingSecret { .. }), "{error:?}");
        }
    }

    #[test]
    fn labels_and_locks() {
        let f = Fixture::new();
        let resolved = f.resolve(&hook("driver", "driver"), Defaults::default()).unwrap();
        assert_eq!(resolved.label(), "aw");
        assert_eq!(resolved.lock_path(), f.dir.path().join("aw.lock"));
        assert_eq!(resolved.paths().state_dir(), f.dir.path().join("home/state"));
    }

    /// Writes a plugin called `name` under `<dir>/plugins/<name>`, with
    /// `extra` fields in its `plugin.json`, a skill, an `mcp.json` with one
    /// server, a program and an aw hook file.
    fn write_plugin(f: &Fixture, name: &str, extra: &str) -> PathBuf {
        let root = f.dir.path().join("plugins").join(name);
        for (path, text) in [
            (
                "plugin.json",
                format!(
                    r#"{{"$schema": "{}", "name": "{name}"{extra}}}"#,
                    crate::plugin::PLUGIN_SCHEMA
                ),
            ),
            (
                "skills/pdf/SKILL.md",
                "---\nname: pdf\ndescription: d\n---\n".to_string(),
            ),
            (
                "mcp.json",
                format!(
                    r#"{{"$schema": "{}", "mcpServers": {{"v": {{"type": "stdio", "command": "./bin/server"}}}}}}"#,
                    crate::plugin::MCP_SCHEMA
                ),
            ),
            ("bin/server", "#!/bin/sh\n".to_string()),
            ("dev.prettysmart.aw/lint.wasm", "not really wasm".to_string()),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        root
    }

    const LINT: &str = r#", "extensions": {"dev.prettysmart.aw": {"hooks": [{"name": "lint", "kind": "gate", "path": "lint.wasm", "config": {"strict": true}, "permissions": {"process": ["sh"]}, "limits": {"memory_mb": 4000}}]}, "com.other": {"x": 1}}"#;

    #[test]
    fn a_plugin_expands_into_its_parts_between_the_defaults_and_the_manifest() {
        let f = Fixture::new();
        let root = write_plugin(&f, "acme.tools", LINT).canonicalize().unwrap();
        let text = format!(
            "{}[[plugin]]\npath = \"plugins/acme.tools\"\npermissions = {{ process = [\"./bin/server\", \"npx\"], http = [\"deploy.example.com:443\"] }}\nhooks.lint = {{ permissions = {{ env = [\"LANG\"] }}, config = {{ level = 2 }} }}\n",
            hook("driver", "driver")
        );
        let resolved = f.resolve(&text, Defaults::new(vec![default("context")])).unwrap();
        assert_eq!(
            names(&resolved),
            [
                "driver",
                "acme.tools:skills",
                "acme.tools:mcp",
                "acme.tools:lint",
                "context"
            ],
            "plugins sit between the defaults and the manifest"
        );
        let plugin = &resolved.plugins()[0];
        assert_eq!((plugin.name.as_str(), &plugin.root), ("acme.tools", &root));
        assert!(plugin.data.ends_with("plugins/acme.tools"), "{:?}", plugin.data);
        // The temporary directory can itself be reached through a link (as
        // on macOS), and none of the data directory exists yet: the nearest
        // ancestor that does is the one whose links are resolved.
        let wanted = f.home.data_dir().join("plugins/acme.tools");
        let (exists, real) = wanted
            .ancestors()
            .find_map(|ancestor| Some((ancestor, ancestor.canonicalize().ok()?)))
            .unwrap();
        assert_eq!(
            plugin.data,
            real.join(wanted.strip_prefix(exists).unwrap()),
            "named with links resolved as far as it exists"
        );
        assert!(
            !f.home.data_dir().exists(),
            "resolving a manifest, which comes before its approval, writes nothing"
        );
        // Loading its components makes the directory.
        resolved.check_plugins(&mut crate::Lockfile::default(), true).unwrap();
        assert!(plugin.data.is_dir());
        assert_eq!(plugin.data.canonicalize().unwrap(), plugin.data);
        assert!(resolved.warnings().is_empty(), "{:?}", resolved.warnings());

        let skills = resolved.hook("acme.tools:skills").unwrap();
        assert!(matches!(&skills.origin, HookOrigin::Plugin { plugin, .. } if plugin == "acme.tools"));
        assert_eq!(skills.declared_kinds, [HookKind::Context, HookKind::Tools]);
        assert_eq!(skills.grants.fs.len(), 1);
        assert_eq!(skills.grants.fs[0].host, root.join("skills"));
        assert_eq!(skills.grants.fs[0].mode, FsMode::ReadOnly);
        assert!(skills.source.written().starts_with("aw:skills@"));

        let mcp = resolved.hook("acme.tools:mcp").unwrap();
        let fs: Vec<_> = mcp.grants.fs.iter().map(|grant| (&grant.host, grant.mode)).collect();
        assert_eq!(fs, [(&root, FsMode::ReadOnly), (&plugin.data, FsMode::ReadWrite)]);
        assert_eq!(
            mcp.grants.process,
            [
                root.join("bin/server").to_string_lossy().into_owned(),
                "npx".to_string()
            ],
            "`./` programs resolve in the plugin"
        );
        assert_eq!(mcp.grants.http.len(), 1);
        assert!(mcp.grants.env.is_empty() && !mcp.grants.terminal);
        assert_eq!(
            mcp.config.get("file").map(str::to_string),
            Some(root.join("mcp.json").to_string_lossy().into_owned())
        );

        let lint = resolved.hook("acme.tools:lint").unwrap();
        assert_eq!(lint.grants.env, ["LANG"], "the manifest's grants");
        assert!(lint.grants.process.is_empty(), "never the plugin's own");
        assert_eq!(lint.limits, Limits::default(), "nor its limits");
        assert_eq!(lint.config.get("strict"), Some("true"));
        assert_eq!(lint.config.get("level"), Some("2"));
        assert_eq!(lint.sha256, Some(Digest::of(b"not really wasm")));
        assert_eq!(lint.declared_kinds, [HookKind::Gate]);
    }

    #[test]
    fn the_manifest_names_a_plugins_hooks_in_full_to_replace_or_remove_them() {
        let f = Fixture::new();
        write_plugin(&f, "acme.tools", "");
        let plugin = "[[plugin]]\npath = \"plugins/acme.tools\"\n";
        let text = format!("{}{plugin}", hook("driver", "driver"));
        let resolved = f.resolve(&text, Defaults::default()).unwrap();
        assert!(resolved.hook("acme.tools:mcp").is_some());
        let removed = format!("remove = [\"acme.tools:mcp\"]\n{}{plugin}", hook("driver", "driver"));
        let resolved = f.resolve(&removed, Defaults::default()).unwrap();
        assert_eq!(names(&resolved), ["driver", "acme.tools:skills"]);
        let replaced = format!(
            "{}{plugin}{}replace = true\n",
            hook("driver", "driver"),
            hook("acme.tools:mcp", "tools")
        );
        let resolved = f.resolve(&replaced, Defaults::default()).unwrap();
        assert!(matches!(
            resolved.hook("acme.tools:mcp").unwrap().origin,
            HookOrigin::Manifest(_)
        ));
    }

    #[test]
    fn a_plugins_hook_loads_only_when_the_manifest_names_it_and_never_picks_its_stacks() {
        let f = Fixture::new();
        write_plugin(
            &f,
            "p",
            r#", "extensions": {"dev.prettysmart.aw": {"hooks": [{"name": "judge", "kind": "gate", "path": "lint.wasm", "stack": "lenient", "uses": {"model": "cheap"}}]}}"#,
        );
        // Listed for its skills: its gate is not loaded, and the user is told.
        let text = format!("{}[[plugin]]\npath = \"plugins/p\"\n", hook("driver", "driver"));
        let resolved = f.resolve(&text, Defaults::default()).unwrap();
        assert!(resolved.hook("p:judge").is_none());
        let warnings: Vec<String> = resolved.warnings().iter().map(ToString::to_string).collect();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("`judge`") && warning.contains("hooks.judge = {}")),
            "{warnings:#?}"
        );
        // Named: it loads, in the main stack, calling the main stacks.
        let text = format!("{text}hooks = {{ judge = {{}} }}\n");
        let resolved = f.resolve(&text, Defaults::default()).unwrap();
        let judge = resolved.hook("p:judge").unwrap();
        assert_eq!(judge.stack, StackName::main());
        assert!(judge.uses.is_empty());
        assert_eq!(judge.declared_kinds, [HookKind::Gate]);
    }

    #[test]
    fn broken_parts_are_left_out_with_warnings() {
        let f = Fixture::new();
        let root = write_plugin(
            &f,
            "p",
            r#", "homepage": "h", "skills": "./s", "extensions": {"dev.prettysmart.aw": {"hooks": [{"name": "a", "path": "../../outside.wasm"}, {"name": "b", "path": "lint.wasm", "config": {"key": {"env": "HOME"}}}, {"name": "skills", "path": "lint.wasm"}, {"nope": 1}]}}"#,
        );
        std::fs::write(root.join("mcp.json"), r#"{"mcpServers": {}}"#).unwrap();
        std::fs::write(root.join("hooks.json"), "{}").unwrap();
        std::fs::write(f.dir.path().join("plugins/outside.wasm"), "x").unwrap();
        let text = format!("{}[[plugin]]\npath = \"plugins/p\"\n", hook("driver", "driver"));
        let resolved = f.resolve(&text, Defaults::default()).unwrap();
        assert_eq!(names(&resolved), ["driver", "p:skills"]);
        let codes: Vec<String> = resolved
            .warnings()
            .iter()
            .map(|warning| match &**warning {
                ManifestError::PluginIgnored { message, .. } => format!("ignored {message}"),
                ManifestError::PluginMcpInvalid { .. } => "mcp".to_string(),
                ManifestError::PluginHookInvalid { hook, message, .. } => format!("hook {hook}: {message}"),
                other => other.to_string(),
            })
            .collect();
        assert_eq!(codes.len(), 7, "{codes:#?}");
        assert!(
            codes[0].contains("`skills` is not in the Agent Plugins 1.0.0 schema"),
            "{codes:#?}"
        );
        assert!(codes[1].contains("hooks.json"), "{codes:#?}");
        assert_eq!(codes[2], "mcp");
        assert!(
            codes[3].starts_with("hook `a`: `../../outside.wasm` is not a file inside"),
            "{codes:#?}"
        );
        assert!(
            codes[4].starts_with("hook `b`: its `config` reads an environment variable"),
            "{codes:#?}"
        );
        assert!(
            codes[5].starts_with("hook `skills`: its name is already used"),
            "{codes:#?}"
        );
        assert!(codes[6].starts_with("hook number 4"), "{codes:#?}");
    }

    #[test]
    fn plugin_errors() {
        let f = Fixture::new();
        let root = write_plugin(&f, "p", LINT);
        let driver = hook("driver", "driver");
        let resolve = |entry: &str| f.resolve(&format!("{driver}[[plugin]]\n{entry}"), Defaults::default());
        assert!(matches!(
            resolve("path = \"plugins/none\"\n"),
            Err(ManifestError::PluginMissing { .. })
        ));
        let parse = |entry: &str| {
            Manifest::parse(SourceFile::new(
                f.dir.path().join("aw.toml"),
                format!("[aw]\nmanifest = 1\n[[plugin]]\n{entry}"),
            ))
        };
        assert!(matches!(
            parse("path = \"plugins/p\"\nname = \"p\"\n"),
            Err(ManifestError::PluginSource { .. })
        ));
        assert!(matches!(
            parse("skills = false\n"),
            Err(ManifestError::PluginSource { .. })
        ));
        assert!(matches!(
            parse("name = \"Bad\"\n"),
            Err(ManifestError::InvalidName { .. })
        ));
        assert!(matches!(
            resolve("path = \"plugins/p\"\nhooks.other = {}\n"),
            Err(ManifestError::UnknownPluginHook { ships, .. }) if *ships == ["lint".to_string()]
        ));
        assert!(matches!(
            resolve("path = \"plugins/p\"\npermissions = { process = [\"./../../x\"] }\n"),
            Err(ManifestError::PluginProgramOutside { .. })
        ));
        assert!(matches!(
            parse("path = \"plugins/p\"\npermissions = { fs = [{ host = \"{cwd}\" }] }\n"),
            Err(ManifestError::InvalidGrant { .. })
        ));
        std::fs::write(root.join("plugin.json"), r#"{"name": "p"}"#).unwrap();
        match resolve("path = \"plugins/p\"\n") {
            Err(ManifestError::InvalidPlugin { message, .. }) => assert!(message.contains("`$schema` is missing")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_named_plugin_is_in_the_aw_config_and_its_files_are_pinned() {
        let f = Fixture::new();
        let root = f.home.config_dir().join("plugins/devtools");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("plugin.json"),
            format!(
                r#"{{"$schema": "{}", "name": "devtools"}}"#,
                crate::plugin::PLUGIN_SCHEMA
            ),
        )
        .unwrap();
        let text = format!("{}[[plugin]]\nname = \"devtools\"\n", hook("driver", "driver"));
        let resolved = f.resolve(&text, Defaults::default()).unwrap();
        assert_eq!(names(&resolved), ["driver"], "a plugin with no parts adds no hooks");
        let mut lock = crate::Lockfile::default();
        resolved.check_plugins(&mut lock, true).unwrap();
        assert_eq!(
            lock.plugin_pin("devtools", "name:devtools"),
            Some(&resolved.plugins()[0].digest)
        );
        std::fs::write(root.join("README.md"), "changed").unwrap();
        let changed = f.resolve(&text, Defaults::default()).unwrap();
        assert!(!resolved.plugins()[0].is_unchanged());
        assert!(changed.plugins()[0].is_unchanged());
        std::fs::remove_dir_all(&changed.plugins()[0].data).unwrap();
        assert!(matches!(
            changed.verify_plugins(&lock),
            Err(ManifestError::PluginChanged { .. })
        ));
        resolved.verify_plugins(&lock).unwrap();
        assert!(!changed.plugins()[0].data.exists(), "checking the pins writes nothing");
        assert!(matches!(
            changed.check_plugins(&mut lock.clone(), true),
            Err(ManifestError::PluginChanged { .. })
        ));
        changed.check_plugins(&mut lock, false).unwrap();
        assert_eq!(
            lock.plugin_pin("devtools", "name:devtools"),
            Some(&changed.plugins()[0].digest)
        );
        let without = f.resolve(&hook("driver", "driver"), Defaults::default()).unwrap();
        without.check_plugins(&mut lock, true).unwrap();
        assert_eq!(
            lock.plugin_pin("devtools", "name:devtools"),
            None,
            "dropped with the entry"
        );
    }
}
