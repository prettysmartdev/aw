//! [`ResolvedManifest`]: a manifest merged with the defaults and the
//! environment, validated and ready for the engine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::ResolvedConfig;
use crate::defaults::{DefaultHook, Defaults};
use crate::digest::Digest;
use crate::env::ProcessEnv;
use crate::home::AwHome;
use crate::manifest::{
    ConversationAccess, FsMode, HookEntry, HookKind, HttpGrant, LogSettings, Manifest, ManifestError, SourceRef,
    StackName,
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
    log: LogSettings,
    paths: RolePaths,
}

/// One hook, ready to load.
#[derive(Debug, Clone)]
pub struct ResolvedHook {
    /// Unique name.
    pub name: String,
    /// The hook's kind.
    pub kind: HookKind,
    /// The stack it belongs to within its kind.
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
        self.kind == HookKind::Driver || self.grants.conversation == ConversationAccess::Write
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
}

/// A directory preopened for a hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preopen {
    /// The host directory, absolute.
    pub host: PathBuf,
    /// The path the hook sees.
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
        self.manifest_path.with_extension("lock")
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

    /// The session's one driver; none only when built
    /// [`without_driver`](ResolvedManifestBuilder::without_driver).
    pub fn driver(&self) -> Option<&ResolvedHook> {
        self.driver.and_then(|index| self.hooks.get(index))
    }

    /// The hooks of one stack, outermost first.
    pub fn stack(&self, kind: HookKind, stack: &StackName) -> impl Iterator<Item = &ResolvedHook> {
        let stack = stack.clone();
        self.hooks
            .iter()
            .filter(move |hook| hook.kind == kind && hook.stack == stack)
    }

    /// Logging settings.
    pub fn log(&self) -> &LogSettings {
        &self.log
    }

    /// Where this run writes.
    pub fn paths(&self) -> &RolePaths {
        &self.paths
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

    /// Merges, resolves and validates.
    pub fn build(self) -> Result<ResolvedManifest, ManifestError> {
        let manifest = &self.manifest;
        let defaults: &[DefaultHook] = if manifest.defaults { self.defaults.hooks() } else { &[] };
        let replaces_default = |entry: &HookEntry| defaults.iter().any(|d| d.name == entry.name);
        let mut hooks = Vec::new();
        for entry in manifest.hooks.iter().filter(|entry| !replaces_default(entry)) {
            hooks.push(self.resolve_entry(entry)?);
        }
        for default in defaults {
            match manifest.hooks.iter().find(|entry| entry.name == default.name) {
                Some(entry) => hooks.push(self.resolve_entry(entry)?),
                None => hooks.push(from_default(default)),
            }
        }
        let driver = match check_one_driver(&hooks, manifest.path()) {
            Err(ManifestError::NoDriver { .. }) if !self.driver_required => None,
            driver => Some(driver?),
        };
        check_uses(&hooks, manifest)?;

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
            driver,
            log: manifest.log.clone(),
            paths,
        })
    }

    fn resolve_entry(&self, entry: &HookEntry) -> Result<ResolvedHook, ManifestError> {
        let defaults = Limits::default();
        Ok(ResolvedHook {
            name: entry.name.clone(),
            kind: entry.kind,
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
        })
    }

    fn grants(&self, entry: &HookEntry) -> Result<Grants, ManifestError> {
        let cwd = self.env.cwd().to_string_lossy();
        let fs = entry
            .permissions
            .fs
            .iter()
            .map(|grant| {
                let host = self.manifest.dir().join(grant.host.replace("{cwd}", &cwd));
                if !host.is_dir() {
                    return Err(ManifestError::GrantPathMissing {
                        hook: entry.name.clone(),
                        path: host,
                        location: grant.location.clone(),
                    });
                }
                Ok(Preopen {
                    host,
                    guest: grant.guest.clone(),
                    mode: grant.mode,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Grants {
            fs,
            http: entry.permissions.http.clone(),
            env: entry.permissions.env.clone(),
            process: entry.permissions.process.clone(),
            conversation: entry.permissions.conversation,
        })
    }
}

fn from_default(default: &DefaultHook) -> ResolvedHook {
    ResolvedHook {
        name: default.name.clone(),
        kind: default.kind,
        stack: StackName::main(),
        source: default.source.clone(),
        sha256: default.sha256,
        uses: BTreeMap::new(),
        config: ResolvedConfig::default(),
        grants: Grants::default(),
        limits: Limits::default(),
        origin: HookOrigin::Default,
    }
}

/// Returns the index of the one driver.
fn check_one_driver(hooks: &[ResolvedHook], path: &Path) -> Result<usize, ManifestError> {
    let mut drivers = hooks
        .iter()
        .enumerate()
        .filter(|(_, hook)| hook.kind == HookKind::Driver);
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

fn check_uses(hooks: &[ResolvedHook], manifest: &Manifest) -> Result<(), ManifestError> {
    for entry in &manifest.hooks {
        for (kind, stack) in &entry.uses {
            let exists = hooks.iter().any(|hook| hook.kind == *kind && &hook.stack == stack);
            if !exists {
                return Err(ManifestError::UnknownStack {
                    hook: entry.name.clone(),
                    kind: *kind,
                    stack: stack.to_string(),
                    location: entry.uses_location.clone().unwrap_or_else(|| entry.location.clone()),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
            ResolvedManifest::builder(manifest, &self.env, &self.home)
                .defaults(defaults)
                .build()
        }
    }

    fn hook(name: &str, kind: &str) -> String {
        format!("[[hook]]\nname = \"{name}\"\nkind = \"{kind}\"\npath = \"{name}.wasm\"\n")
    }

    fn default(name: &str, kind: HookKind) -> DefaultHook {
        DefaultHook {
            name: name.into(),
            kind,
            source: SourceRef::path(format!("/defaults/{name}.wasm"), Path::new("/")),
            sha256: None,
        }
    }

    fn defaults() -> Defaults {
        Defaults::new(vec![
            default("driver", HookKind::Driver),
            default("context", HookKind::Context),
            default("gate", HookKind::Gate),
        ])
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
    fn same_name_replaces_a_default_in_place() {
        let f = Fixture::new();
        let resolved = f
            .resolve(
                &format!("{}{}", hook("context", "context"), hook("outer", "context")),
                defaults(),
            )
            .unwrap();
        assert_eq!(names(&resolved), ["outer", "driver", "context", "gate"]);
        let context = resolved.hook("context").unwrap();
        assert!(matches!(context.origin, HookOrigin::Manifest(_)));
        assert_eq!(context.source, SourceRef::path("context.wasm", f.dir.path()));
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
            ResolvedManifest::builder(manifest, &f.env, &f.home)
                .defaults(Defaults::default())
                .without_driver()
                .build()
        };
        assert!(resolve(&hook("model", "model")).unwrap().driver().is_none());
        assert!(matches!(
            resolve(&format!("{}{}", hook("one", "driver"), hook("two", "driver"))),
            Err(ManifestError::MultipleDrivers { .. })
        ));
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
        assert_eq!(fs[0].host, f.dir.path());
        assert_eq!(fs[0].mode, FsMode::ReadWrite);
        assert_eq!(fs[1].host, f.dir.path().join("data"));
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
        let resolved = ResolvedManifest::builder(manifest, &env, &f.home).build().unwrap();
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
