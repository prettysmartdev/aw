//! aw's own components: the default hooks merged under every manifest that
//! keeps `[aw] defaults = true`, and the components `aw init` starts with.

use std::path::{Path, PathBuf};

use crate::digest::Digest;
use crate::env::ProcessEnv;
use crate::manifest::SourceRef;
use crate::metadata::{ComponentMetadata, MetadataError};
use crate::oci::{AW_NAMESPACE, AW_REGISTRY, OciReference, Reference};
use crate::published;
use crate::setup::ModelSetup;

/// The variable that points aw at locally built components instead of the
/// published ones, for developing aw itself.
pub const DEV_COMPONENTS_VAR: &str = crate::vars::AW_DEV_COMPONENTS;

/// Where `make dev` installs the components it built, and where a dev build
/// loads aw's own components from: `dev-components/` in the cache
/// (`$AW_CACHE_DIR`, else the aw home's), beside the fetched components in
/// `blobs/`. `aw cache clean` leaves it alone. `None` without a home.
pub fn dev_components_dir(env: &ProcessEnv) -> Option<PathBuf> {
    let cache = match env.path_var(crate::vars::AW_CACHE_DIR) {
        Some(cache) => cache,
        None => crate::home::AwHome::resolve(env).ok()?.cache_dir().to_path_buf(),
    };
    Some(cache.join("dev-components"))
}

/// Where aw's own components come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Components {
    /// The registry, at the versions and digests this release pins.
    Published,
    /// A directory of components built with `make guest`, unpinned.
    Local(PathBuf),
}

/// The default hooks, in stack order: name, component, and whether it is
/// granted the terminal. Each joins the stack of every kind its component
/// exports; `ui` is both the output and the prompt hook, one instance
/// sharing the terminal. Only `input` and `ui` read from or write to the
/// terminal, so only they are granted it (`security.md` rule 16).
const DEFAULT_HOOKS: [(&str, &str, bool); 5] = [
    ("driver", "driver-default", false),
    ("input", "input-stdin", true),
    ("context", "context-basic", false),
    ("gate", "gate-ask", false),
    ("ui", "output-cli", true),
];

/// The model components `aw init` offers, in the order it lists their
/// setup presets when none is ready.
pub const STARTER_MODELS: [&str; 2] = ["model-anthropic", "model-openai"];

/// The component of the file tools `aw init` offers.
pub const STARTER_FILES: &str = "tools-fs";

/// The component `aw init` adds with the file tools, to give the agent the
/// project's `AGENTS.md`.
pub const STARTER_PROJECT: &str = "context-system";

/// The component of the manifest tools `aw init` offers, so the agent can
/// change itself from the first chat.
pub const STARTER_MANIFEST: &str = "tools-manifest";

impl Components {
    /// The local directory in [`DEV_COMPONENTS_VAR`] when it is set; else,
    /// in a dev build, [`dev_components_dir`], where `make dev` puts them;
    /// else the published components. A build that no release pinned has
    /// none to fetch, so it uses the components built in its own checkout.
    pub fn from_env(env: &ProcessEnv) -> Self {
        Self::choose(env, unreleased_checkout())
    }

    fn choose(env: &ProcessEnv, checkout: Option<&Path>) -> Self {
        if let Some(dir) = env.path_var(DEV_COMPONENTS_VAR) {
            return Components::Local(dir);
        }
        if env.dev_build()
            && let Some(dir) = dev_components_dir(env)
        {
            return Components::Local(dir);
        }
        match checkout {
            Some(dir) if dir.is_dir() => Components::Local(dir.to_path_buf()),
            _ => Components::Published,
        }
    }

    /// The source of component `name` (such as `tools-fs`) at exactly this
    /// release's version, with the digest the release pins it to; none for
    /// local components.
    pub fn pinned(&self, name: &str) -> (SourceRef, Option<Digest>) {
        match self {
            Components::Published => {
                let digest = published_component(name)
                    .and_then(|component| component.digest)
                    .and_then(|digest| digest.parse().ok());
                (aw_source(name, published::VERSION), digest)
            }
            Components::Local(dir) => (local_source(dir, name), None),
        }
    }

    /// The setup presets of component `name` as this release pinned them,
    /// copied from its metadata when it was published, so setup needs no
    /// fetch. `None` for local components, whose own metadata holds them,
    /// and for a component without presets.
    pub fn published_setup(&self, name: &str) -> Option<Result<Vec<ModelSetup>, MetadataError>> {
        match self {
            Components::Published => published_component(name)
                .and_then(|component| component.setup)
                .map(ComponentMetadata::parse_setup),
            Components::Local(_) => None,
        }
    }

    /// The metadata this release copied of the published component `source`
    /// names, `aw:<name>@<version>`: its setup presets and settings, so
    /// reading a manifest's flags needs no fetch. None for any other source,
    /// for local components and for a component the table does not know.
    pub fn published_metadata(&self, source: &SourceRef) -> Option<ComponentMetadata> {
        let (Components::Published, SourceRef::Oci { reference, .. }) = (self, source) else {
            return None;
        };
        let name = reference
            .repository
            .strip_prefix(&format!("{AW_NAMESPACE}/aw-"))
            .filter(|_| reference.registry == AW_REGISTRY)?;
        let component = published_component(name)?;
        let mut json = serde_json::Map::new();
        if let Some(setup) = component.setup {
            json.insert("setup".to_string(), serde_json::from_str(setup).ok()?);
        }
        if let Some(settings) = component.settings {
            json.insert("settings".to_string(), serde_json::from_str(settings).ok()?);
        }
        let text = serde_json::Value::Object(json).to_string();
        ComponentMetadata::parse([text.as_bytes()]).ok()
    }

    /// The config keys and settings this release copied of the component
    /// `source` names, so a hook's config can be checked before anything
    /// is fetched: `aw:<name>@<version>` at this release's version or
    /// series, or, in a development build, a file of the components
    /// directory. None for any other source and for a component the table
    /// does not know.
    pub fn declared_config(&self, source: &SourceRef) -> Option<ComponentMetadata> {
        let name = match (self, source) {
            (Components::Published, SourceRef::Oci { reference, .. }) => {
                let current = match &reference.reference {
                    Reference::Tag(tag) => *tag == release_series() || tag == published::VERSION,
                    Reference::Digest(_) => false,
                };
                reference
                    .repository
                    .strip_prefix(&format!("{AW_NAMESPACE}/aw-"))
                    .filter(|_| current && reference.registry == AW_REGISTRY)?
                    .to_string()
            }
            (Components::Local(dir), SourceRef::Path { resolved, .. }) => {
                let same = |path: &Path| {
                    path == resolved
                        || matches!((path.canonicalize(), resolved.canonicalize()), (Ok(a), Ok(b)) if a == b)
                };
                published::COMPONENTS
                    .iter()
                    .map(|component| component.name)
                    .find(
                        |name| matches!(local_source(dir, name), SourceRef::Path { resolved, .. } if same(&resolved)),
                    )?
                    .to_string()
            }
            _ => return None,
        };
        let component = published_component(&name)?;
        let info: PublishedInfo = serde_json::from_str(component.info).ok()?;
        let mut json = serde_json::Map::new();
        json.insert("config".to_string(), serde_json::Value::Array(info.config));
        if let Some(settings) = component.settings {
            json.insert("settings".to_string(), serde_json::from_str(settings).ok()?);
        }
        let text = serde_json::Value::Object(json).to_string();
        ComponentMetadata::parse([text.as_bytes()]).ok()
    }

    /// Every component this release publishes, as a hook author or the model
    /// may add one: how a `[[hook]]` names it, its kinds, a one-line
    /// description, the grants it asks for and the config keys it reads,
    /// from the published table.
    /// A development build names the local files instead.
    pub fn available(&self) -> Vec<AvailableComponent> {
        published::COMPONENTS
            .iter()
            .filter_map(|component| {
                let info: PublishedInfo = serde_json::from_str(component.info).ok()?;
                let grants = serde_json::json!({ "permissions": info.permissions }).to_string();
                let grants = ComponentMetadata::parse([grants.as_bytes()])
                    .map(|metadata| metadata.permissions)
                    .unwrap_or_default();
                let config = serde_json::json!({ "config": info.config }).to_string();
                let config = ComponentMetadata::parse([config.as_bytes()])
                    .ok()
                    .and_then(|metadata| metadata.config)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|key| !key.hidden)
                    .collect();
                let source = self.starter(component.name);
                let entry = match &source {
                    SourceRef::Oci { written, .. } => format!("source = {}", toml::Value::from(written.as_str())),
                    SourceRef::Path { written, .. } => format!("path = {}", toml::Value::from(written.as_str())),
                };
                Some(AvailableComponent {
                    source: source.written().to_string(),
                    entry,
                    kinds: info.kinds,
                    description: info.description,
                    grants,
                    config,
                })
            })
            .collect()
    }

    /// The file of component `name`, for local components.
    pub fn local_file(&self, name: &str) -> Option<PathBuf> {
        match self {
            Components::Published => None,
            Components::Local(dir) => match local_source(dir, name) {
                SourceRef::Path { resolved, .. } => Some(resolved),
                SourceRef::Oci { .. } => None,
            },
        }
    }

    /// The source a new manifest entry names component `name` by:
    /// `aw:<name>@<major>.<minor>`, so `aw update` moves it to later patch
    /// releases, or the local file.
    pub fn starter(&self, name: &str) -> SourceRef {
        match self {
            Components::Published => aw_source(name, &release_series()),
            Components::Local(dir) => local_source(dir, name),
        }
    }

    /// The default hooks these components provide.
    pub fn defaults(&self) -> Defaults {
        Defaults::with_components(
            self.clone(),
            DEFAULT_HOOKS
                .iter()
                .map(|(hook, component, terminal)| {
                    let (source, sha256) = self.pinned(component);
                    DefaultHook {
                        name: (*hook).to_string(),
                        source,
                        sha256,
                        terminal: *terminal,
                    }
                })
                .collect(),
        )
    }
}

/// What the published table says of a component, besides its digest and
/// metadata.
#[derive(serde::Deserialize)]
struct PublishedInfo {
    description: String,
    kinds: Vec<String>,
    #[serde(default)]
    permissions: serde_json::Value,
    /// The config keys its `aw:metadata` declares.
    #[serde(default)]
    config: Vec<serde_json::Value>,
}

/// One of aw's published components, as [`Components::available`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableComponent {
    /// How a `[[hook]]` names it: `aw:<name>@<major>.<minor>`, or a local
    /// file in a development build.
    pub source: String,
    /// The line of a `[[hook]]` table that names it: `source = "…"` or
    /// `path = "…"`.
    pub entry: String,
    /// The hook kinds it exports, and `commands` when it offers commands.
    pub kinds: Vec<String>,
    /// What it does, in one line.
    pub description: String,
    /// The grants it asks for.
    pub grants: Vec<crate::PermissionRequest>,
    /// The config keys a manifest may set for it, without those aw sets
    /// itself.
    pub config: Vec<crate::ConfigKeyDecl>,
}

/// What the published table says of component `name` (such as `tools-fs`).
fn published_component(name: &str) -> Option<&'static published::Published> {
    published::COMPONENTS.iter().find(|component| component.name == name)
}

/// `aw:<name>@<version>`.
fn aw_source(name: &str, version: &str) -> SourceRef {
    SourceRef::Oci {
        written: format!("aw:{name}@{version}"),
        reference: OciReference {
            registry: AW_REGISTRY.to_string(),
            repository: format!("{AW_NAMESPACE}/aw-{name}"),
            reference: Reference::Tag(version.to_string()),
        },
    }
}

/// `<dir>/aw_<name>.wasm`, as `make guest` names it.
fn local_source(dir: &Path, name: &str) -> SourceRef {
    let path = dir.join(format!("aw_{}.wasm", name.replace('-', "_")));
    SourceRef::Path {
        written: path.to_string_lossy().into_owned(),
        resolved: path,
    }
}

/// Where `make guest` puts components in the checkout this binary was built
/// from, when no release pinned this build. The repository's
/// `.cargo/config.toml` sets [`DEV_COMPONENTS_VAR`] at build time.
fn unreleased_checkout() -> Option<&'static Path> {
    let released = published::COMPONENTS.iter().any(|component| component.digest.is_some());
    option_env!("AW_DEV_COMPONENTS").filter(|_| !released).map(Path::new)
}

/// This release's `major.minor`.
pub(crate) fn release_series() -> String {
    published::VERSION.splitn(3, '.').take(2).collect::<Vec<_>>().join(".")
}

/// The default hooks, each at the bottom of the main stack of every kind it
/// joins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Defaults {
    hooks: Vec<DefaultHook>,
    /// Where aw's own components come from, for the hooks plugins expand
    /// into; the published ones when none is given.
    components: Option<Components>,
}

/// One default hook. A manifest entry replaces it, in its place, only with
/// the same name and `replace = true`; [`layers`](crate::layers) merges them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultHook {
    /// The hook's name, conventionally its kind.
    pub name: String,
    /// The component.
    pub source: SourceRef,
    /// The digest the release pins it to; none for local components.
    pub sha256: Option<Digest>,
    /// Whether it is granted the terminal, as a manifest entry is with
    /// `permissions = { terminal = true }`.
    pub terminal: bool,
}

impl Defaults {
    /// The defaults of this build of aw in `env`: the published components,
    /// or those in [`DEV_COMPONENTS_VAR`] when it is set.
    pub fn builtin(env: &ProcessEnv) -> Self {
        Components::from_env(env).defaults()
    }

    /// The default hooks with their components built in `dir`.
    pub fn local(dir: &Path) -> Self {
        Components::Local(dir.to_path_buf()).defaults()
    }

    /// A custom set of defaults, in stack order.
    pub fn new(hooks: Vec<DefaultHook>) -> Self {
        Self {
            hooks,
            components: None,
        }
    }

    /// The default hooks of `components`, which also serve the hooks
    /// plugins expand into.
    pub fn with_components(components: Components, hooks: Vec<DefaultHook>) -> Self {
        Self {
            hooks,
            components: Some(components),
        }
    }

    /// Where aw's own components come from.
    pub fn components(&self) -> Components {
        self.components.clone().unwrap_or(Components::Published)
    }

    /// The default hooks.
    pub fn hooks(&self) -> &[DefaultHook] {
        &self.hooks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_published_declaration_parses() {
        for name in published::COMPONENTS.iter().map(|component| component.name) {
            let metadata = Components::Published.declared_config(&aw_source(name, &release_series()));
            assert!(metadata.is_some_and(|metadata| metadata.config.is_some()), "{name}");
        }
    }

    #[test]
    fn the_defaults_are_one_hook_per_component() {
        let defaults = Defaults::local(Path::new("/components"));
        let names: Vec<_> = defaults.hooks().iter().map(|hook| hook.name.as_str()).collect();
        assert_eq!(names, ["driver", "input", "context", "gate", "ui"]);
        assert_eq!(defaults.hooks()[4].source.written(), "/components/aw_output_cli.wasm");
        assert_eq!(
            defaults.hooks()[0].source.written(),
            "/components/aw_driver_default.wasm"
        );
        assert!(defaults.hooks().iter().all(|hook| hook.sha256.is_none()));
        let terminal: Vec<_> = defaults
            .hooks()
            .iter()
            .filter(|hook| hook.terminal)
            .map(|hook| hook.name.as_str())
            .collect();
        assert_eq!(terminal, ["input", "ui"], "only the hooks that use the terminal get it");
    }

    #[test]
    fn available_components_come_from_the_published_table() {
        let available = Components::Published.available();
        assert_eq!(available.len(), published::COMPONENTS.len());
        let usage = available
            .iter()
            .find(|component| component.source.starts_with("aw:status-usage@"))
            .unwrap();
        assert_eq!(usage.source, format!("aw:status-usage@{}", release_series()));
        assert_eq!(usage.entry, format!("source = \"{}\"", usage.source));
        assert_eq!(usage.kinds, ["output", "commands"]);
        assert!(usage.description.contains("status line"), "{}", usage.description);
        assert_eq!(usage.grants, [crate::PermissionRequest::Status(1)]);
        let manifest = available
            .iter()
            .find(|component| component.source.starts_with("aw:tools-manifest@"))
            .unwrap();
        assert_eq!(manifest.grants, [crate::PermissionRequest::Manifest]);

        let local = Components::Local(PathBuf::from("/components")).available();
        let usage = local
            .iter()
            .find(|component| component.source.ends_with("aw_status_usage.wasm"))
            .unwrap();
        assert_eq!(usage.entry, "path = \"/components/aw_status_usage.wasm\"");
    }

    #[test]
    fn declared_config_comes_from_the_table_for_this_releases_components_only() {
        let keys = |metadata: Option<ComponentMetadata>| -> Option<Vec<String>> {
            Some(metadata?.config?.into_iter().map(|key| key.key).collect())
        };
        let published = Components::Published;
        let shell = keys(published.declared_config(&aw_source("tools-shell", &release_series()))).unwrap();
        assert!(shell.contains(&"program".to_string()), "{shell:?}");
        assert!(keys(published.declared_config(&aw_source("tools-shell", published::VERSION))).is_some());
        assert_eq!(
            published.declared_config(&aw_source("tools-shell", "0.0")),
            None,
            "another version"
        );
        assert_eq!(published.declared_config(&aw_source("nope", &release_series())), None);
        let anthropic = published
            .declared_config(&aw_source("model-anthropic", &release_series()))
            .unwrap();
        assert!(!anthropic.settings.is_empty(), "settings come too, for flags");

        let dir = PathBuf::from("/components");
        let local = Components::Local(dir.clone());
        assert!(keys(local.declared_config(&local_source(&dir, "tools-shell"))).is_some());
        assert_eq!(
            local.declared_config(&local_source(Path::new("/elsewhere"), "tools-shell")),
            None
        );
        assert_eq!(
            local.declared_config(&aw_source("tools-shell", &release_series())),
            None
        );
    }

    #[test]
    fn published_defaults_name_this_release() {
        let defaults = Components::Published.defaults();
        let driver = &defaults.hooks()[0];
        assert_eq!(
            driver.source.written(),
            format!("aw:driver-default@{}", published::VERSION)
        );
        assert_eq!(driver.source, SourceRef::oci(driver.source.written()).unwrap());
        let starter = Components::Published.starter("tools-fs");
        assert_eq!(starter.written(), format!("aw:tools-fs@{}", release_series()));
        assert_eq!(starter, SourceRef::oci(starter.written()).unwrap());
    }

    #[test]
    fn the_dev_variable_selects_local_components() {
        let env = ProcessEnv::new("/repo").with_var(DEV_COMPONENTS_VAR, "target/wasm32-wasip3/release");
        let components = Components::from_env(&env);
        assert_eq!(
            components,
            Components::Local(PathBuf::from("/repo/target/wasm32-wasip3/release"))
        );
        assert_eq!(
            components.starter("model-openai").written(),
            "/repo/target/wasm32-wasip3/release/aw_model_openai.wasm"
        );
        assert_eq!(Components::choose(&ProcessEnv::new("/"), None), Components::Published);
    }

    #[test]
    fn an_unreleased_build_uses_its_checkout() {
        let checkout = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new("/repo");
        assert_eq!(
            Components::choose(&env, Some(checkout.path())),
            Components::Local(checkout.path().to_path_buf())
        );
        assert_eq!(
            Components::choose(&env, Some(Path::new("/not/built"))),
            Components::Published
        );
        let chosen = env.clone().with_var(DEV_COMPONENTS_VAR, "/elsewhere");
        assert_eq!(
            Components::choose(&chosen, Some(checkout.path())),
            Components::Local(PathBuf::from("/elsewhere"))
        );
    }

    #[test]
    fn a_dev_build_uses_the_components_make_dev_installed() {
        let checkout = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new("/repo").with_var("AW_HOME", "/home/u/.aw");
        let dev = env.clone().with_dev_build(true);
        let installed = PathBuf::from("/home/u/.aw/cache/dev-components");
        assert_eq!(dev_components_dir(&dev), Some(installed.clone()));
        assert_eq!(Components::choose(&dev, None), Components::Local(installed.clone()));
        assert_eq!(
            Components::choose(&dev, Some(checkout.path())),
            Components::Local(installed),
            "the installed components beat the checkout the binary was built from"
        );
        let moved = dev.clone().with_var("AW_CACHE_DIR", "/c");
        assert_eq!(
            Components::choose(&moved, None),
            Components::Local(PathBuf::from("/c/dev-components"))
        );
        let chosen = dev.with_var(DEV_COMPONENTS_VAR, "/elsewhere");
        assert_eq!(
            Components::choose(&chosen, None),
            Components::Local(PathBuf::from("/elsewhere"))
        );
        // A release build never looks there.
        assert_eq!(Components::choose(&env, None), Components::Published);
    }

    /// The table names every component in `guest/components/`, each digest
    /// is valid, and the defaults are among them.
    #[test]
    fn the_published_table_is_complete() {
        let guest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guest/components");
        let mut built: Vec<String> = std::fs::read_dir(&guest)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter_map(|name| name.strip_prefix("aw-").map(str::to_string))
            .collect();
        built.sort();
        let listed: Vec<&str> = published::COMPONENTS.iter().map(|component| component.name).collect();
        assert_eq!(listed, built);
        for published::Published {
            name,
            digest,
            setup,
            settings,
            info,
        } in published::COMPONENTS
        {
            assert!(serde_json::from_str::<PublishedInfo>(info).is_ok(), "{name}");
            if let Some(settings) = settings {
                let json = format!("{{\"settings\":{settings}}}");
                assert!(ComponentMetadata::parse([json.as_bytes()]).is_ok(), "{name}");
            }
            assert!(digest.is_none_or(|digest| digest.parse::<Digest>().is_ok()), "{name}");
            assert!(
                setup.is_none_or(|setup| ComponentMetadata::parse_setup(setup).is_ok()),
                "{name}"
            );
        }
        for (_, component, _) in DEFAULT_HOOKS {
            assert!(listed.contains(&component), "{component}");
        }
        for model in STARTER_MODELS {
            let setup = Components::Published.published_setup(model);
            assert!(
                setup.is_some_and(|setup| setup.is_ok_and(|setup| !setup.is_empty())),
                "{model}"
            );
        }
        assert!(listed.contains(&STARTER_FILES));
        assert!(listed.contains(&STARTER_PROJECT));
        assert_eq!(published::VERSION, env!("CARGO_PKG_VERSION"));
        let (source, _) = Components::Published.pinned("model-anthropic");
        let metadata = Components::Published.published_metadata(&source).unwrap();
        assert!(!metadata.setup.is_empty());
        assert!(Components::Local("/x".into()).published_metadata(&source).is_none());
    }
}
