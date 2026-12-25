//! Development and release tasks for the aw repository, run with
//! `cargo xtask <task>`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// WIT packages in dependency order: each may depend only on those before it.
const WIT_PACKAGES: &[&str] = &[
    "wit/deps/clocks.wit",
    "wit/deps/random.wit",
    "wit/deps/filesystem.wit",
    "wit/deps/sockets.wit",
    "wit/deps/cli.wit",
    "wit/deps/http.wit",
    "wit/deps/config.wit",
    "wit/aw-hooks",
    "wit/aw-host",
    "wit/aw-worlds",
];

/// The `aw:*` packages as each earlier release shipped them, frozen: the
/// host keeps loading components built against them (`wit.md` rule 2), and
/// fixtures built against them test that it does.
const RELEASED_WIT: &[&str] = &["wit/released/v0.1.0", "wit/released/v0.2.0"];

/// The crate of offline fakes and fixtures: any crate may use it from
/// `cargo test`, none may ship it, so it is only ever a dev-dependency.
const TEST_ONLY: &str = "aw-test";

/// The host crates and the workspace crates each may depend on. Layers depend
/// only downward (`aspec/architecture/grand-architecture.md`).
const ALLOWED_DEPENDENCIES: &[(&str, &[&str])] = &[
    ("aw-data", &[]),
    ("aw-engine", &["aw-data"]),
    ("aw-command", &["aw-data", "aw-engine"]),
    ("aw-cli", &["aw-command"]),
    ("aw", &["aw-cli"]),
    ("aw-test", &["aw-data", "aw-engine"]),
    ("xtask", &["aw-data"]),
];

const USAGE: &str = "usage: cargo xtask <wit-check|layers|skills|sync [--write]|published [dir]|dev-components>";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = workspace_root();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["wit-check"] => wit_check(&root),
        ["layers"] => layers(&root),
        ["skills"] => skills(&root),
        ["sync"] => sync(&root, false),
        ["sync", "--write"] => sync(&root, true),
        ["published"] => published(&root, &root.join(GUEST_OUTPUT)),
        ["published", dir] => published(&root, Path::new(dir)),
        ["dev-components"] => dev_components(&root),
        _ => bail!(USAGE),
    }
}

/// Where `make guest` puts the components.
const GUEST_OUTPUT: &str = "target/wasm32-wasip3/release";

/// Copies every component `make guest` built to the directory a dev build
/// loads aw's own components from (`aw_data::dev_components_dir`), in place
/// of those there: `make dev` runs it after installing the dev build.
fn dev_components(root: &Path) -> Result<()> {
    let env = aw_data::ProcessEnv::capture().context("reading the environment")?;
    let dir = aw_data::dev_components_dir(&env).context("cannot find the aw home: set AW_HOME")?;
    aw_data::create_private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    for entry in std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "wasm") {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    let names = guest_components(root)?;
    for name in &names {
        let bytes = component_bytes(&root.join(GUEST_OUTPUT), name)?;
        let file = dir.join(format!("aw_{}.wasm", name.replace('-', "_")));
        aw_data::write_atomic(&file, &bytes).with_context(|| format!("writing {}", file.display()))?;
    }
    println!("installed {} components to {}", names.len(), dir.display());
    Ok(())
}

/// The table of published components aw pins its defaults to.
const PUBLISHED_TABLE: &str = "crates/aw-data/src/published.rs";

/// Writes the published-components table from the components built in
/// `dir`, with their digests: the release-components workflow runs it on
/// the exact bytes it publishes.
fn published(root: &Path, dir: &Path) -> Result<()> {
    let version = workspace_version(root)?;
    let mut rows = Vec::new();
    for name in guest_components(root)? {
        let bytes = component_bytes(dir, &name)?;
        rows.push(Row {
            digest: Some(aw_data::Digest::of(&bytes).to_string()),
            setup: metadata_array(&bytes, "setup").with_context(|| format!("aw-{name}'s `aw:metadata`"))?,
            settings: metadata_array(&bytes, "settings").with_context(|| format!("aw-{name}'s `aw:metadata`"))?,
            info: info(root, &name, &bytes)
                .with_context(|| format!("aw-{name}'s description, kinds and permissions"))?,
            name,
        });
    }
    std::fs::write(root.join(PUBLISHED_TABLE), table(&version, &rows)?)?;
    println!("wrote {PUBLISHED_TABLE} for {version}");
    Ok(())
}

/// Checks what is copied from the guest into the host: the published
/// table's setup presets and settings match the components `make guest` built, and the
/// toolchain and aw-sdk version `aw new` scaffolds are the guest's. With `--write`, rewrites the
/// table's presets, keeping its digests.
fn sync(root: &Path, write: bool) -> Result<()> {
    let mut problems = Vec::new();
    let channel = toolchain_channel(&std::fs::read_to_string(root.join("guest/rust-toolchain.toml"))?)
        .context("guest/rust-toolchain.toml names no channel")?;
    let scaffold = std::fs::read_to_string(root.join(SCAFFOLD_SOURCE))?;
    if !scaffold.contains(&format!("const TOOLCHAIN_CHANNEL: &str = \"{channel}\";")) {
        problems.push(format!(
            "{SCAFFOLD_SOURCE}: set `const TOOLCHAIN_CHANNEL: &str = \"{channel}\";`, the channel of guest/rust-toolchain.toml"
        ));
    }
    let host = workspace_version(root)?;
    let guest = package_version(&root.join("guest/Cargo.toml"))?;
    if host != guest {
        problems.push(format!(
            "guest/Cargo.toml: set version = \"{host}\": `aw new` scaffolds `aw-sdk = \"{host}\"`, the host's version"
        ));
    }
    let path = root.join(PUBLISHED_TABLE);
    let current = std::fs::read_to_string(&path)?;
    let digests = table_digests(&current);
    let dir = root.join(GUEST_OUTPUT);
    let mut rows = Vec::new();
    for name in guest_components(root)? {
        let bytes = component_bytes(&dir, &name)?;
        rows.push(Row {
            digest: digests
                .iter()
                .find(|(known, _)| *known == name)
                .and_then(|(_, digest)| digest.clone()),
            setup: metadata_array(&bytes, "setup").with_context(|| format!("aw-{name}'s `aw:metadata`"))?,
            settings: metadata_array(&bytes, "settings").with_context(|| format!("aw-{name}'s `aw:metadata`"))?,
            info: info(root, &name, &bytes)
                .with_context(|| format!("aw-{name}'s description, kinds and permissions"))?,
            name,
        });
    }
    let expected = table(&workspace_version(root)?, &rows)?;
    if expected != current {
        if write {
            std::fs::write(&path, expected)?;
            println!("wrote {PUBLISHED_TABLE}");
        } else {
            problems.push(format!(
                "{PUBLISHED_TABLE} does not match the components `make guest` built: run `cargo xtask sync --write`"
            ));
        }
    }
    if problems.is_empty() {
        println!("the host's copies of guest data are in sync");
        Ok(())
    } else {
        bail!("{}", problems.join("\n"))
    }
}

/// The source of `aw new`, which names the guest toolchain.
const SCAFFOLD_SOURCE: &str = "crates/aw-command/src/new.rs";

/// One component of the published table.
struct Row {
    name: String,
    digest: Option<String>,
    setup: Option<String>,
    settings: Option<String>,
    /// `{"description", "kinds", "permissions", "config"}`, as JSON.
    info: String,
}

/// The text of the published table.
fn table(version: &str, rows: &[Row]) -> Result<String> {
    let mut lines = String::new();
    for row in rows {
        let digest = row
            .digest
            .as_ref()
            .map_or("None".to_string(), |digest| format!("Some(\"{digest}\")"));
        let raw = |json: &Option<String>, what: &str| match json {
            Some(json) if json.contains("\"#") => bail!("aw-{}'s {what} contain `\"#`", row.name),
            Some(json) => Ok(format!("Some(r#\"{json}\"#)")),
            None => Ok("None".to_string()),
        };
        let setup = raw(&row.setup, "setup presets")?;
        let settings = raw(&row.settings, "settings")?;
        if row.info.contains("\"#") {
            bail!("aw-{}'s description contains `\"#`", row.name);
        }
        let info = format!("r#\"{}\"#", row.info);
        lines.push_str(&format!(
            "    (\"{}\", {digest}, {setup}, {settings}, {info}),\n",
            row.name
        ));
    }
    Ok(format!("{}{lines}];\n", TABLE_HEAD.replace("{version}", version)))
}

/// The text of the published table before its lines, with `{version}` for
/// the release's. `scripts/` read and rewrite the lines and the version as
/// text (`scripts/published-digests.sh`, `set-version.sh`, `release.sh`).
const TABLE_HEAD: &str = r#"// Generated by `cargo xtask published`: the release-components workflow
// writes it with the digests it publishes and `make release` commits it;
// `cargo xtask sync --write` rewrites the setup presets and settings of the
// components `make guest` built. Do not edit.

/// The aw release these components were published with.
pub(crate) const VERSION: &str = "{version}";

/// One component published to `ghcr.io/prettysmartdev/aw-<name>`.
pub(crate) struct Published {
    pub(crate) name: &'static str,
    /// The SHA-256 of its bytes; `None` until a release publishes it.
    pub(crate) digest: Option<&'static str>,
    /// The `setup` presets of its `aw:metadata`, as JSON, when it has any.
    pub(crate) setup: Option<&'static str>,
    /// The `settings` of its `aw:metadata`, as JSON, when it has any.
    pub(crate) settings: Option<&'static str>,
    /// What the model is told of it, as JSON: its one-line description (the
    /// crate's), the hook kinds it exports, the permissions its
    /// `aw:metadata` asks for and the config keys it declares.
    pub(crate) info: &'static str,
}

/// Names the fields of the table's lines, which the release scripts read
/// and rewrite as text.
macro_rules! published {
    ($(($name:literal, $digest:expr, $setup:expr, $settings:expr, $info:literal),)*) => {
        &[$(Published {
            name: $name,
            digest: $digest,
            setup: $setup,
            settings: $settings,
            info: $info,
        }),*]
    };
}

/// Every published component: its name, digest, setup presets, settings and
/// info.
#[rustfmt::skip]
pub(crate) const COMPONENTS: &[Published] = published![
"#;

/// The digests of a published table, by component.
fn table_digests(text: &str) -> Vec<(String, Option<String>)> {
    text.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("(\"")?;
            let (name, rest) = rest.split_once('"')?;
            let rest = rest.trim_start_matches([',', ' ']);
            let digest = rest
                .strip_prefix("Some(\"")
                .and_then(|rest| rest.split_once('"'))
                .map(|(digest, _)| digest.to_string());
            Some((name.to_string(), digest))
        })
        .collect()
}

/// The bytes of component `name` built in `dir`.
fn component_bytes(dir: &Path, name: &str) -> Result<Vec<u8>> {
    let file = dir.join(format!("aw_{}.wasm", name.replace('-', "_")));
    std::fs::read(&file).with_context(|| format!("{} is missing: run `make guest`", file.display()))
}

/// The `key` array (`setup` presets or `settings`) of a component's
/// `aw:metadata` sections, as one compact JSON array; none when it declares
/// none.
fn metadata_array(bytes: &[u8], key: &str) -> Result<Option<String>> {
    let mut presets = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        if let wasmparser::Payload::CustomSection(section) = payload?
            && section.name() == "aw:metadata"
        {
            for object in serde_json::Deserializer::from_slice(section.data()).into_iter::<Value>() {
                if let Some(Value::Array(setup)) = object?.get(key) {
                    presets.extend(setup.iter().cloned());
                }
            }
        }
    }
    if presets.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string(&Value::Array(presets))?))
}

/// What the published table says of component `name` for a model to
/// choose it: the `description` of its crate, the hook kinds it exports and
/// the permissions its `aw:metadata` asks for and the config keys it
/// declares, as one compact JSON object. A component that declares no
/// config keys is refused.
fn info(root: &Path, name: &str, bytes: &[u8]) -> Result<String> {
    let manifest = root.join(format!("guest/components/aw-{name}/Cargo.toml"));
    let text = std::fs::read_to_string(&manifest).with_context(|| format!("cannot read {}", manifest.display()))?;
    let description = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("description = "))
        .map(|value| value.trim().trim_matches('"').to_string())
        .with_context(|| format!("{} has no description", manifest.display()))?;
    let mut kinds = Vec::new();
    let mut permissions = serde_json::Map::new();
    let mut config: Option<Vec<Value>> = None;
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        match payload? {
            wasmparser::Payload::ComponentExportSection(exports) => {
                for export in exports {
                    let export = export?;
                    let name = export.name.name;
                    let kind = name
                        .strip_prefix("aw:hooks/")
                        .and_then(|rest| rest.split('@').next())
                        .filter(|kind| HOOK_KINDS.contains(kind) || *kind == "commands");
                    if let Some(kind) = kind
                        && !kinds.contains(&kind.to_string())
                    {
                        kinds.push(kind.to_string());
                    }
                }
            }
            wasmparser::Payload::CustomSection(section) if section.name() == "aw:metadata" => {
                for object in serde_json::Deserializer::from_slice(section.data()).into_iter::<Value>() {
                    let object = object?;
                    if let Some(Value::Object(asked)) = object.get("permissions") {
                        permissions.extend(asked.clone());
                    }
                    if let Some(Value::Array(keys)) = object.get("config") {
                        config.get_or_insert_with(Vec::new).extend(keys.iter().cloned());
                    }
                }
            }
            _ => {}
        }
    }
    kinds.sort_by_key(|kind| {
        HOOK_KINDS
            .iter()
            .position(|known| known == kind)
            .unwrap_or(HOOK_KINDS.len())
    });
    let config = config.with_context(|| {
        format!("aw-{name} declares no config keys: derive `aw::Config` on its config struct, so the model is told how to configure it")
    })?;
    Ok(serde_json::to_string(&serde_json::json!({
        "description": description,
        "kinds": kinds,
        "permissions": permissions,
        "config": config,
    }))?)
}

/// The `channel` of a `rust-toolchain.toml`.
fn toolchain_channel(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix("channel")?.trim_start().strip_prefix('=')?;
        Some(value.trim().trim_matches('"').to_string())
    })
}

/// The workspace's version.
fn workspace_version(root: &Path) -> Result<String> {
    package_version(&root.join("Cargo.toml"))
}

/// The `version` of `[workspace.package]` in a workspace manifest.
fn package_version(manifest: &Path) -> Result<String> {
    let text = std::fs::read_to_string(manifest).with_context(|| format!("cannot read {}", manifest.display()))?;
    text.split("[workspace.package]")
        .nth(1)
        .and_then(|section| section.lines().find_map(|line| line.trim().strip_prefix("version = ")))
        .map(|value| value.trim_matches('"').to_string())
        .with_context(|| format!("{} has no [workspace.package] version", manifest.display()))
}

/// aw's own components, by name (`tools-fs` for `guest/components/aw-tools-fs`), sorted.
fn guest_components(root: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(root.join("guest/components"))
        .context("guest/components is missing")?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_prefix("aw-")
                .map(str::to_string)
        })
        .collect();
    names.sort();
    Ok(names)
}

/// The hook kinds of `aw-sdk`; each has an authoring skill `aw-<kind>-hooks`.
const HOOK_KINDS: &[&str] = &[
    "driver", "input", "context", "model", "tools", "gate", "prompt", "output",
];

/// The longest a skill's `SKILL.md` may be, in lines.
const MAX_SKILL_LINES: usize = 500;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// Parses and resolves every WIT package, so a broken contract fails the lint.
fn wit_check(root: &Path) -> Result<()> {
    let mut resolve = wit_parser::Resolve::default();
    for package in WIT_PACKAGES {
        let path = root.join(package);
        resolve
            .push_path(&path)
            .with_context(|| format!("invalid WIT in {package}"))?;
    }
    let mut count = resolve.packages.len();
    for release in RELEASED_WIT {
        let mut resolve = wit_parser::Resolve::default();
        for package in WIT_PACKAGES.iter().filter(|package| package.starts_with("wit/deps/")) {
            resolve
                .push_path(root.join(package))
                .with_context(|| format!("invalid WIT in {package}"))?;
        }
        for package in ["aw-hooks", "aw-host", "aw-worlds"] {
            let path = format!("{release}/{package}");
            resolve
                .push_path(root.join(&path))
                .with_context(|| format!("invalid WIT in {path}"))?;
        }
        count += 3;
    }
    println!("WIT ok: {count} packages");
    Ok(())
}

/// Checks both workspaces against `grand-architecture.md`: every host crate
/// depends only on the crates its layer allows, every guest crate only on
/// the guest crates its place allows, and neither side on the other, by
/// path or by name. Dev-dependencies follow the same tables; the one
/// exception is `aw-test`, which any host crate may use from its tests.
fn layers(root: &Path) -> Result<()> {
    let host = cargo_metadata(root, &std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))?;
    // The rustup proxy, so the guest's own toolchain file applies.
    let guest = cargo_metadata(&root.join("guest"), "cargo")?;
    let host = packages(&host, root)?;
    let guest = packages(&guest, root)?;
    let mut violations = host_violations(&host, &guest);
    violations.extend(guest_violations(&guest, &host));
    if violations.is_empty() {
        println!("layers ok: {} host and {} guest crates", host.len(), guest.len());
        Ok(())
    } else {
        bail!("layer violations:\n  {}", violations.join("\n  "))
    }
}

/// `cargo metadata` of the workspace in `dir`, without dependencies'
/// own packages.
fn cargo_metadata(dir: &Path, cargo: &str) -> Result<Value> {
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(dir)
        .env_remove("RUSTUP_TOOLCHAIN")
        .output()
        .with_context(|| format!("failed to run cargo metadata in {}", dir.display()))?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// A workspace crate and what it depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Package {
    name: String,
    /// The crate's directory, relative to the repository root.
    dir: String,
    dependencies: Vec<Dependency>,
}

/// One dependency of a [`Package`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct Dependency {
    name: String,
    dev: bool,
    /// Its directory relative to the repository root, for a path
    /// dependency; `../` when it is outside the repository.
    path: Option<String>,
}

/// The packages of `metadata`, with paths relative to `root`.
fn packages(metadata: &Value, root: &Path) -> Result<Vec<Package>> {
    let relative = |path: &str| {
        Path::new(path)
            .strip_prefix(root)
            .map_or_else(|_| "../".to_string(), |rest| rest.to_string_lossy().replace('\\', "/"))
    };
    let packages = metadata["packages"].as_array().context("no packages")?;
    Ok(packages
        .iter()
        .map(|package| Package {
            name: package["name"].as_str().unwrap_or_default().to_string(),
            dir: Path::new(package["manifest_path"].as_str().unwrap_or_default())
                .parent()
                .map(|dir| relative(&dir.to_string_lossy()))
                .unwrap_or_default(),
            dependencies: package["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|dependency| Dependency {
                    name: dependency["name"].as_str().unwrap_or_default().to_string(),
                    dev: dependency["kind"].as_str() == Some("dev"),
                    path: dependency["path"].as_str().map(relative),
                })
                .collect(),
        })
        .collect())
}

/// What the host crates may depend on.
fn host_violations(host: &[Package], guest: &[Package]) -> Vec<String> {
    let workspace: Vec<&str> = host.iter().map(|package| package.name.as_str()).collect();
    let mut violations = Vec::new();
    for package in host {
        let name = &package.name;
        let Some((_, allowed)) = ALLOWED_DEPENDENCIES.iter().find(|(crate_name, _)| crate_name == name) else {
            violations.push(format!("{name} is not assigned a layer in xtask"));
            continue;
        };
        for dependency in &package.dependencies {
            let dep = dependency.name.as_str();
            let guest_crate = guest.iter().any(|guest| guest.name == dep)
                || dependency
                    .path
                    .as_deref()
                    .is_some_and(|path| path.starts_with("guest/"));
            if guest_crate {
                violations.push(format!("{name} depends on guest crate {dep}"));
            } else if dep == TEST_ONLY {
                if !dependency.dev {
                    violations.push(format!("{name} may depend on {dep} only as a dev-dependency"));
                }
            } else if workspace.contains(&dep) && !allowed.contains(&dep) {
                let kind = if dependency.dev { "dev-dependency" } else { "dependency" };
                violations.push(format!("{name} must not have {dep} as a {kind}"));
            }
        }
    }
    violations
}

/// Which workspace crates a guest crate may depend on.
type Allowed = fn(&str) -> bool;

/// The guest workspace's crates by place: the workspace crates each may
/// depend on, and whether it may use `wit-bindgen` itself. Components and
/// providers reach WIT only through the SDK; fixtures leave the SDK out on
/// purpose, to test the contract alone, except for the fixtures testing the SDK's
/// settings, commands and `outermost` macros and step outcomes end to end.
fn guest_allowed(package: &Package) -> Option<(Allowed, bool)> {
    fn sdk_or_provider(dep: &str) -> bool {
        dep == "aw-sdk" || dep.starts_with("aw-provider-")
    }
    fn sdk(dep: &str) -> bool {
        dep == "aw-sdk"
    }
    fn macros(dep: &str) -> bool {
        dep == "aw-sdk-macros"
    }
    fn nothing(_: &str) -> bool {
        false
    }
    match (package.name.as_str(), package.dir.as_str()) {
        ("aw-sdk-macros", _) => Some((nothing, false)),
        ("aw-sdk", _) => Some((macros, true)),
        (name, _) if name.starts_with("aw-provider-") => Some((sdk, false)),
        (_, dir) if dir.starts_with("guest/components/") => Some((sdk_or_provider, false)),
        ("fixture-outermost" | "fixture-settings" | "fixture-step-driver", _) => Some((sdk, false)),
        (_, dir) if dir.starts_with("guest/fixtures/") => Some((nothing, true)),
        _ => None,
    }
}

/// What the guest crates may depend on.
fn guest_violations(guest: &[Package], host: &[Package]) -> Vec<String> {
    let workspace: Vec<&str> = guest.iter().map(|package| package.name.as_str()).collect();
    let mut violations = Vec::new();
    for package in guest {
        let name = &package.name;
        let Some((allowed, bindgen)) = guest_allowed(package) else {
            violations.push(format!(
                "{name} is not assigned a place in the guest workspace in xtask"
            ));
            continue;
        };
        for dependency in &package.dependencies {
            let dep = dependency.name.as_str();
            let kind = if dependency.dev { "dev-dependency" } else { "dependency" };
            let host_crate = host.iter().any(|host| host.name == dep)
                || dependency
                    .path
                    .as_deref()
                    .is_some_and(|path| path.starts_with("crates/"));
            if host_crate {
                violations.push(format!("{name} depends on host crate {dep}"));
            } else if dep == "wit-bindgen" && !bindgen {
                violations.push(format!(
                    "{name} must not use wit-bindgen directly: only aw-sdk and the fixtures do"
                ));
            } else if workspace.contains(&dep) && !allowed(dep) {
                violations.push(format!("{name} must not have {dep} as a {kind}"));
            }
        }
    }
    violations
}

/// Checks the Agent Skills in `skills/` and the plugin manifest: names match
/// their directories, descriptions are present and short, bodies stay under
/// the line limit, relative links resolve, every hook kind has a skill, and
/// every Rust snippet, there and in `docs/`, compiles against the current
/// `aw-sdk` or is marked `rust ignore: <reason>`.
fn skills(root: &Path) -> Result<()> {
    let plugin = std::fs::read_to_string(root.join("plugin.json")).context("plugin.json is missing")?;
    let mut problems = check_plugin(&plugin);
    let dir = root.join("skills");
    let mut names = Vec::new();
    let mut snippets = Vec::new();
    for entry in std::fs::read_dir(&dir).context("skills/ is missing")? {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = std::fs::read_to_string(path.join("SKILL.md"))
            .with_context(|| format!("{dir_name}/SKILL.md is missing"))?;
        problems.extend(check_skill(&dir_name, &path, &text));
        let files = std::iter::once((path.join("SKILL.md"), text)).chain(references(&path));
        collect_snippets(root, files, &mut snippets, &mut problems);
        names.push(dir_name);
    }
    // The user documentation shows the same SDK, so its snippets are held
    // to the same rule.
    let docs = std::fs::read_dir(root.join("docs"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .filter_map(|path| Some((path.clone(), std::fs::read_to_string(&path).ok()?)));
    collect_snippets(root, docs, &mut snippets, &mut problems);
    for kind in HOOK_KINDS {
        let name = format!("aw-{kind}-hooks");
        if !names.contains(&name) {
            problems.push(format!("no skill for {kind} hooks: add skills/{name}/SKILL.md"));
        }
    }
    if problems.is_empty() {
        problems.extend(compile_snippets(root, &snippets)?);
    }
    if problems.is_empty() {
        println!("skills ok: {}, {} Rust snippets compile", names.len(), snippets.len());
        Ok(())
    } else {
        bail!("skill problems:\n  {}", problems.join("\n  "))
    }
}

/// Adds the Rust snippets of `files` that must compile to `snippets`, with
/// the file's path from `root`, and a problem for each block marked
/// `ignore` without a reason.
fn collect_snippets(
    root: &Path,
    files: impl Iterator<Item = (PathBuf, String)>,
    snippets: &mut Vec<(String, Snippet)>,
    problems: &mut Vec<String>,
) {
    for (file, text) in files {
        let shown = file.strip_prefix(root).unwrap_or(&file).display().to_string();
        match rust_snippets(&text) {
            Ok(found) => snippets.extend(found.into_iter().map(|snippet| (shown.clone(), snippet))),
            Err(line) => problems.push(format!(
                "{shown}:{line}: a Rust block must compile; mark one that cannot `rust ignore: <reason>`"
            )),
        }
    }
}

/// A Rust code block of a Markdown file that must compile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snippet {
    /// The line of the opening fence, counting from 1.
    line: usize,
    code: String,
}

/// The Rust blocks of `text` that must compile: every block fenced as
/// `rust`, except those fenced `rust ignore: <reason>`. A block marked
/// `ignore` without a reason is an error, at its line.
fn rust_snippets(text: &str) -> Result<Vec<Snippet>, usize> {
    let mut snippets = Vec::new();
    let mut open: Option<(usize, bool, String)> = None;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        let Some(info) = trimmed.strip_prefix("```") else {
            if let Some((_, _, code)) = &mut open {
                code.push_str(line);
                code.push('\n');
            }
            continue;
        };
        if let Some((line, compiles, code)) = open.take() {
            if compiles {
                snippets.push(Snippet { line, code });
            }
            continue;
        }
        let info = info.trim();
        let (language, attributes) = info
            .split_once(|c: char| c.is_whitespace() || c == ',')
            .unwrap_or((info, ""));
        let compiles = match (language, attributes.trim()) {
            ("rust", "") => true,
            ("rust", attributes) => match attributes.strip_prefix("ignore:") {
                Some(reason) if !reason.trim().is_empty() => false,
                _ => return Err(index + 1),
            },
            _ => false,
        };
        open = Some((index + 1, compiles, String::new()));
    }
    Ok(snippets)
}

/// Where the snippets are compiled, under the host's `target/`.
const SNIPPETS_DIR: &str = "target/skill-snippets";

/// Compiles each snippet as its own crate for `wasm32-wasip3`, with the
/// guest toolchain, against the guest's `aw-sdk` and provider crates and
/// the versions in `guest/Cargo.lock`, offline. Returns a problem for each
/// snippet that does not compile.
fn compile_snippets(root: &Path, snippets: &[(String, Snippet)]) -> Result<Vec<String>> {
    if snippets.is_empty() {
        return Ok(Vec::new());
    }
    let dir = root.join(SNIPPETS_DIR);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).with_context(|| format!("cannot clear {}", dir.display()))?;
    }
    let guest = root.join("guest");
    let mut members = Vec::new();
    for (index, (file, snippet)) in snippets.iter().enumerate() {
        let name = format!("snippet-{index}");
        let crate_dir = dir.join(&name);
        std::fs::create_dir_all(&crate_dir)?;
        std::fs::write(crate_dir.join("Cargo.toml"), snippet_manifest(&name, &guest))?;
        std::fs::write(
            crate_dir.join("lib.rs"),
            format!(
                "//! {file}:{line}\n#![allow(dead_code, unused_imports, unused_variables)]\n{code}",
                line = snippet.line,
                code = snippet.code
            ),
        )?;
        members.push(format!("\"{name}\""));
    }
    std::fs::write(
        dir.join("Cargo.toml"),
        format!("[workspace]\nresolver = \"3\"\nmembers = [{}]\n", members.join(", ")),
    )?;
    std::fs::copy(guest.join("Cargo.lock"), dir.join("Cargo.lock")).context("guest/Cargo.lock is missing")?;
    let channel = toolchain_channel(&std::fs::read_to_string(guest.join("rust-toolchain.toml"))?)
        .context("guest/rust-toolchain.toml names no channel")?;
    let output = Command::new("cargo")
        .args([
            "check",
            "--offline",
            "--workspace",
            "--keep-going",
            "--quiet",
            "--message-format",
            "short",
        ])
        .args(["--target", "wasm32-wasip3", "--target-dir"])
        .arg(root.join("target"))
        .current_dir(&dir)
        // The rustup proxy, with the guest's toolchain.
        .env("RUSTUP_TOOLCHAIN", &channel)
        .output()
        .context("failed to run cargo check on the skills' snippets")?;
    if output.status.success() {
        return Ok(Vec::new());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut problems = Vec::new();
    for (index, (file, snippet)) in snippets.iter().enumerate() {
        let prefix = format!("snippet-{index}/lib.rs:");
        let errors: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with(&prefix) && line.contains(": error"))
            .collect();
        for error in errors {
            // The generated file has two lines before the snippet, and the
            // snippet starts on the line after its fence.
            let rest = &error[prefix.len()..];
            let (at, message) = rest.split_once(": ").unwrap_or((rest, ""));
            let line = at
                .split(':')
                .next()
                .and_then(|line| line.parse::<usize>().ok())
                .map_or(snippet.line, |line| snippet.line + line.saturating_sub(2));
            problems.push(format!("{file}:{line}: {message}"));
        }
    }
    if problems.is_empty() {
        problems.push(format!("the skills' Rust snippets do not compile:\n{stderr}"));
    }
    Ok(problems)
}

/// The manifest of the crate a snippet is compiled in: the crates a hook
/// written from the skills depends on.
fn snippet_manifest(name: &str, guest: &Path) -> String {
    let path = |krate: &str| guest.join(krate).display().to_string().replace('\\', "/");
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
         [lib]\npath = \"lib.rs\"\n\n\
         [dependencies]\n\
         aw-sdk = {{ path = \"{sdk}\" }}\n\
         aw-provider-anthropic = {{ path = \"{anthropic}\" }}\n\
         aw-provider-openai = {{ path = \"{openai}\" }}\n\
         futures = \"0.3\"\n\
         schemars = \"1\"\n\
         serde = {{ version = \"1\", features = [\"derive\"] }}\n\
         serde_json = \"1\"\n",
        sdk = path("aw-sdk"),
        anthropic = path("aw-provider-anthropic"),
        openai = path("aw-provider-openai"),
    )
}

/// Checks `plugin.json` as aw checks a plugin it loads
/// (`aw_data::plugin`): the closed Agent Plugins 1.0.0 schema, and no
/// fields it would ignore. Skills are found by convention in `skills/`, so
/// the schema has no key for them.
fn check_plugin(text: &str) -> Vec<String> {
    match aw_data::plugin::PluginManifest::check(text) {
        Ok(plugin) => plugin
            .ignored
            .into_iter()
            .map(|message| format!("plugin.json: {message}"))
            .collect(),
        Err(problems) => problems
            .into_iter()
            .map(|problem| format!("plugin.json: {}", problem.message))
            .collect(),
    }
}

fn check_skill(dir_name: &str, dir: &Path, text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let Some((frontmatter, body)) = text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---\n")) else {
        return vec![format!("{dir_name}: SKILL.md must start with `---` frontmatter")];
    };
    let field = |key: &str| {
        frontmatter.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix(':')?.trim();
            Some(value.trim_matches('"').to_string())
        })
    };
    let name = field("name").unwrap_or_default();
    let valid_name = !name.is_empty()
        && name.len() <= 64
        && name
            .split('-')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    if !valid_name {
        problems.push(format!("{dir_name}: `name` must be lowercase words joined by `-`"));
    }
    if name != dir_name {
        problems.push(format!("{dir_name}: `name` is `{name}`, not the directory name"));
    }
    match field("description") {
        Some(description) if !description.is_empty() && description.len() <= 1024 => {}
        _ => problems.push(format!("{dir_name}: `description` must be 1 to 1024 characters")),
    }
    let lines = body.lines().count();
    if lines >= MAX_SKILL_LINES {
        problems.push(format!(
            "{dir_name}: the body has {lines} lines; move details to references/"
        ));
    }
    let files = std::iter::once((dir.join("SKILL.md"), body.to_string())).chain(references(dir));
    for (path, text) in files {
        let base = path.parent().unwrap_or(dir);
        for link in links(&text) {
            let target = link.split('#').next().unwrap_or(link);
            if !link.contains("://") && !target.is_empty() && !base.join(target).exists() {
                problems.push(format!("{}: the link `{link}` does not resolve", path.display()));
            }
        }
    }
    problems
}

/// The files in a skill's `references/`, with their text.
fn references(dir: &Path) -> Vec<(PathBuf, String)> {
    std::fs::read_dir(dir.join("references"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((entry.path(), std::fs::read_to_string(entry.path()).ok()?)))
        .collect()
}

/// The targets of Markdown links `[text](target)` in `text`.
fn links(text: &str) -> Vec<&str> {
    text.match_indices("](")
        .filter_map(|(start, _)| {
            let rest = &text[start + 2..];
            rest.find(')').map(|end| &rest[..end])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(name: &str, dir: &str, dependencies: &[(&str, bool, Option<&str>)]) -> Package {
        Package {
            name: name.into(),
            dir: dir.into(),
            dependencies: dependencies
                .iter()
                .map(|(name, dev, path)| Dependency {
                    name: (*name).into(),
                    dev: *dev,
                    path: path.map(str::to_string),
                })
                .collect(),
        }
    }

    fn host() -> Vec<Package> {
        vec![
            package("aw-data", "crates/aw-data", &[]),
            package(
                "aw-engine",
                "crates/aw-engine",
                &[("aw-data", false, Some("crates/aw-data"))],
            ),
            package(
                "aw-command",
                "crates/aw-command",
                &[
                    ("aw-engine", false, Some("crates/aw-engine")),
                    ("aw-test", true, Some("crates/aw-test")),
                ],
            ),
            package(
                "aw-test",
                "crates/aw-test",
                &[("aw-engine", false, Some("crates/aw-engine"))],
            ),
        ]
    }

    fn guest() -> Vec<Package> {
        vec![
            package("aw-sdk-macros", "guest/aw-sdk-macros", &[("syn", false, None)]),
            package(
                "aw-sdk",
                "guest/aw-sdk",
                &[
                    ("aw-sdk-macros", false, Some("guest/aw-sdk-macros")),
                    ("wit-bindgen", false, None),
                ],
            ),
            package(
                "aw-provider-openai",
                "guest/aw-provider-openai",
                &[("aw-sdk", false, Some("guest/aw-sdk"))],
            ),
            package(
                "aw-model-openai",
                "guest/components/aw-model-openai",
                &[
                    ("aw-sdk", false, Some("guest/aw-sdk")),
                    ("aw-provider-openai", false, Some("guest/aw-provider-openai")),
                ],
            ),
            package(
                "fixture-model",
                "guest/fixtures/fixture-model",
                &[("wit-bindgen", false, None)],
            ),
        ]
    }

    #[test]
    fn the_published_table_has_the_lines_the_release_scripts_read() {
        let row = |name: &str, digest: Option<&str>| Row {
            name: name.into(),
            digest: digest.map(str::to_string),
            setup: None,
            settings: Some("[]".into()),
            info: "{}".into(),
        };
        let digest = "a".repeat(64);
        let text = table("1.2.3", &[row("tools-fs", Some(&digest)), row("mcp", None)]).unwrap();
        assert!(text.contains("\npub(crate) const VERSION: &str = \"1.2.3\";\n"));
        // The lines as scripts/published-digests.sh, set-version.sh and
        // release.sh match them.
        let lines = format!(
            "    (\"tools-fs\", Some(\"{digest}\"), None, Some(r#\"[]\"#), r#\"{{}}\"#),\n    (\"mcp\", None, None, Some(r#\"[]\"#), r#\"{{}}\"#),\n];\n"
        );
        assert!(text.ends_with(&lines), "{text}");
        assert_eq!(
            table_digests(&text),
            [("tools-fs".to_string(), Some(digest)), ("mcp".to_string(), None)]
        );
    }

    #[test]
    fn the_layers_as_they_are_pass() {
        assert!(host_violations(&host(), &guest()).is_empty());
        assert!(guest_violations(&guest(), &host()).is_empty());
    }

    #[test]
    fn host_crates_depend_downward_also_in_tests() {
        let mut host = host();
        host[0].dependencies.push(Dependency {
            name: "aw-command".into(),
            dev: true,
            path: Some("crates/aw-command".into()),
        });
        host[1].dependencies.push(Dependency {
            name: "aw-test".into(),
            dev: false,
            path: Some("crates/aw-test".into()),
        });
        host[2].dependencies.push(Dependency {
            name: "aw-sdk".into(),
            dev: false,
            path: Some("../elsewhere/aw-sdk".into()),
        });
        host[3].dependencies.push(Dependency {
            name: "renamed".into(),
            dev: true,
            path: Some("guest/aw-sdk".into()),
        });
        host.push(package("aw-new", "crates/aw-new", &[]));
        assert_eq!(
            host_violations(&host, &guest()),
            [
                "aw-data must not have aw-command as a dev-dependency",
                "aw-engine may depend on aw-test only as a dev-dependency",
                "aw-command depends on guest crate aw-sdk",
                "aw-test depends on guest crate renamed",
                "aw-new is not assigned a layer in xtask",
            ]
        );
    }

    #[test]
    fn guest_crates_keep_to_their_place() {
        let mut guest = guest();
        guest[0].dependencies.push(Dependency {
            name: "aw-sdk".into(),
            dev: true,
            path: Some("guest/aw-sdk".into()),
        });
        guest[2].dependencies.push(Dependency {
            name: "aw-provider-anthropic".into(),
            dev: false,
            path: Some("guest/aw-provider-anthropic".into()),
        });
        guest[3].dependencies.push(Dependency {
            name: "wit-bindgen".into(),
            dev: false,
            path: None,
        });
        guest[4].dependencies.push(Dependency {
            name: "aw-data".into(),
            dev: true,
            path: None,
        });
        guest[4].dependencies.push(Dependency {
            name: "data".into(),
            dev: false,
            path: Some("crates/aw-data".into()),
        });
        guest.push(package("aw-provider-anthropic", "guest/aw-provider-anthropic", &[]));
        guest.push(package("stray", "guest/stray", &[]));
        assert_eq!(
            guest_violations(&guest, &host()),
            [
                "aw-sdk-macros must not have aw-sdk as a dev-dependency",
                "aw-provider-openai must not have aw-provider-anthropic as a dependency",
                "aw-model-openai must not use wit-bindgen directly: only aw-sdk and the fixtures do",
                "fixture-model depends on host crate aw-data",
                "fixture-model depends on host crate data",
                "stray is not assigned a place in the guest workspace in xtask",
            ]
        );
    }

    #[test]
    fn plugin_json_is_checked_against_the_schema() {
        let schema = aw_data::plugin::PLUGIN_SCHEMA;
        let plugin = format!(r#"{{"$schema": "{schema}", "name": "aw", "keywords": ["wasm"]}}"#);
        assert!(check_plugin(&plugin).is_empty());
        let plugin = r#"{"$schema": "x", "name": "a--b"}"#;
        assert_eq!(check_plugin(plugin).len(), 2, "{:?}", check_plugin(plugin));
        let plugin = format!(r#"{{"$schema": "{schema}", "name": "aw", "skills": "./skills/"}}"#);
        assert_eq!(
            check_plugin(&plugin),
            ["plugin.json: `skills` is not in the Agent Plugins 1.0.0 schema, so it is ignored"]
        );
        assert_eq!(check_plugin("{}").len(), 2);
    }

    #[test]
    fn rust_blocks_compile_unless_ignored_with_a_reason() {
        let text = "# Title\n\n```rust\nfn a() {}\n```\n\n```toml\nx = 1\n```\n\n```rust ignore: host-side code\nlet x = 1;\n```\n\n  ```rust\n  fn b() {}\n  ```\n";
        assert_eq!(
            rust_snippets(text),
            Ok(vec![
                Snippet {
                    line: 3,
                    code: "fn a() {}\n".into()
                },
                Snippet {
                    line: 15,
                    code: "  fn b() {}\n".into()
                },
            ])
        );
        assert_eq!(rust_snippets("text\n```rust ignore\nlet x = 1;\n```\n"), Err(2));
        assert_eq!(rust_snippets("```rust ignore:   \n```\n"), Err(1));
        assert_eq!(rust_snippets("```rust,ignore\n```\n"), Err(1));
    }
}
