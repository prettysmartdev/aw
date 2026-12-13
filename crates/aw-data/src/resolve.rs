//! [`ResolvedManifest`]: a manifest merged with the defaults and the
//! environment, validated and ready for the engine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::ResolvedConfig;
use crate::defaults::{DefaultHook, Defaults};
use crate::digest::Digest;
use crate::env::ProcessEnv;
use crate::home::AwHome;
use crate::layers::{Layer, LayerHook, UserLayer, merge};
use crate::manifest::{
    Alias, ConversationAccess, FsMode, HookEntry, HookKind, HttpGrant, LogSettings, Manifest, ManifestError,
    SettingOverride, SourceRef, StackName, TerminalSettings,
};
use crate::paths::{PathOverrides, RolePaths};
use crate::source::Location;

/// The default memory cap of a hook, in MiB.
pub const DEFAULT_MEMORY_MB: u32 = 256;
/// The default per-call compute deadline of a hook, in milliseconds.
pub const DEFAULT_CALL_TIMEOUT_MS: u64 = 30_000;

/// A manifest with defaults merged, secrets resolved, paths made absolute and
/// every cross-reference checked.
#[derive(Debug, Clone)]
pub struct ResolvedManifest {
    manifest_path: PathBuf,
    label: String,
    hooks: Vec<ResolvedHook>,
    driver: Option<usize>,
    driver_required: bool,
    bound: bool,
    log: LogSettings,
    paths: RolePaths,
    aliases: Vec<Alias>,
    terminal: TerminalSettings,
    text: String,
    defaults: bool,
    removed: Vec<String>,
    requires: Option<String>,
    pins: BTreeMap<String, Digest>,
}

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
    /// Config for `wasi:config`, secrets resolved.
    pub config: ResolvedConfig,
    /// Granted capabilities.
    pub grants: Grants,
    /// Memory cap and call deadline.
    pub limits: Limits,
    /// Whether the hook comes from the manifest or the defaults.
    pub origin: HookOrigin,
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
}

impl ResolvedHook {
    /// The manifest entry the hook comes from, if any.
    pub fn location(&self) -> Option<&Location> {
        match &self.origin {
            HookOrigin::Manifest(location) => Some(location),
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

/// Where a resolved hook comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOrigin {
    /// A `[[hook]]` entry in the manifest.
    Manifest(Location),
    /// The release's defaults.
    Default,
}

/// Capabilities granted to one hook.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants {
    /// Preopened directories.
    pub fs: Vec<Preopen>,
    /// HTTP destinations.
    pub http: Vec<HttpGrant>,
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
    driver_required: bool,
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
            driver_required: true,
        }
    }

    /// The manifest file.
    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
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

    /// The digest `hook`'s bytes must match: its `sha256`, else the one the
    /// lock pins, once [`pin`](Self::pin) has read the lock.
    pub fn digest_of(&self, hook: &ResolvedHook) -> Option<Digest> {
        hook.sha256.or_else(|| self.pins.get(&hook.name).copied())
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
        let paths = RolePaths::resolve(self.home, &self.overrides, self.env, &manifest.paths, &manifest.log);
        Ok(ResolvedManifest {
            manifest_path: manifest.path().to_path_buf(),
            label,
            hooks,
            driver: None,
            driver_required: self.driver_required,
            bound: false,
            log: manifest.log.clone(),
            paths,
            aliases: manifest.aliases.clone(),
            terminal: manifest.terminal.clone(),
            text: manifest.file().text().to_string(),
            defaults: manifest.defaults,
            removed: manifest.remove.iter().map(|removal| removal.name.clone()).collect(),
            requires: manifest.requires.clone(),
            pins: BTreeMap::new(),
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
            config: ResolvedConfig::resolve(&entry.config, &entry.name, self.env)?,
            grants: self.grants(entry)?,
            limits: Limits {
                memory_mb: entry.limits.memory_mb.unwrap_or(defaults.memory_mb),
                call_timeout_ms: entry.limits.call_timeout_ms.unwrap_or(defaults.call_timeout_ms),
            },
            origin: HookOrigin::Manifest(entry.location.clone()),
            written: WrittenAt {
                stack: entry.stack_location.clone(),
                uses: Some(entry.uses_location.clone().unwrap_or_else(|| entry.location.clone())),
            },
            settings: entry.settings.clone(),
        })
    }

    fn grants(&self, entry: &HookEntry) -> Result<Grants, ManifestError> {
        let cwd = self.env.cwd().to_string_lossy();
        let mut fs: Vec<Preopen> = Vec::new();
        for grant in &entry.permissions.fs {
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
                None => same_path(&host).ok_or_else(|| ManifestError::GrantGuestPath {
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
            });
        }
        Ok(Grants {
            fs,
            http: entry.permissions.http.clone(),
            env: entry.permissions.env.clone(),
            process: entry.permissions.process.clone(),
            conversation: entry.permissions.conversation,
            status: entry.permissions.status,
            terminal: entry.permissions.terminal,
            manifest: entry.permissions.manifest,
            suggest: entry.permissions.suggest,
        })
    }
}

/// The guest path of a directory granted without one: its host path, which
/// must be absolute in the `/` form WASI paths take, and UTF-8.
fn same_path(host: &Path) -> Option<String> {
    host.to_str().filter(|text| text.starts_with('/')).map(str::to_string)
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

    #[test]
    fn only_utf8_absolute_paths_can_be_guest_paths() {
        assert_eq!(same_path(Path::new("/home/me/proj")).as_deref(), Some("/home/me/proj"));
        let error = |path: &Path| {
            ManifestError::GrantGuestPath {
                path: path.to_path_buf(),
                hook: "fs".into(),
                location: SourceFile::new("/m/aw.toml", String::new()).location(0..0),
            }
            .to_string()
        };
        let windows = Path::new("C:\\Users\\me");
        assert_eq!(same_path(windows), None);
        assert!(error(windows).contains("does not start with `/`"), "{}", error(windows));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let path = Path::new(std::ffi::OsStr::from_bytes(b"/home/\xff"));
            assert_eq!(same_path(path), None);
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
    fn labels_and_locks() {
        let f = Fixture::new();
        let resolved = f.resolve(&hook("driver", "driver"), Defaults::default()).unwrap();
        assert_eq!(resolved.label(), "aw");
        assert_eq!(resolved.lock_path(), f.dir.path().join("aw.lock"));
        assert_eq!(resolved.paths().state_dir(), f.dir.path().join("home/state"));
    }
}
