//! Development tasks for the aw repository, run with `cargo run -p xtask -- <task>`.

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
    "wit/aw-host",
    "wit/aw-hooks",
];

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
    ("xtask", &[]),
];

fn main() -> Result<()> {
    let task = std::env::args().nth(1).unwrap_or_default();
    let root = workspace_root();
    match task.as_str() {
        "wit-check" => wit_check(&root),
        "layers" => layers(&root),
        "skills" => skills(&root),
        _ => bail!("usage: cargo run -p xtask -- <wit-check|layers|skills>"),
    }
}

/// The hook kinds of `aw-sdk`; each has an authoring skill `aw-<kind>-hooks`.
const HOOK_KINDS: &[&str] = &[
    "driver",
    "input",
    "context",
    "model",
    "tools",
    "gate",
    "prompt",
    "output",
    "lifecycle",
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
    println!("WIT ok: {} packages", resolve.packages.len());
    Ok(())
}

/// Checks that every host crate depends only on the crates its layer allows,
/// and never on a guest crate.
fn layers(root: &Path) -> Result<()> {
    let output = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(root)
        .output()
        .context("failed to run cargo metadata")?;
    if !output.status.success() {
        bail!("cargo metadata failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let packages = metadata["packages"].as_array().context("no packages")?;
    let workspace: Vec<&str> = packages.iter().filter_map(|p| p["name"].as_str()).collect();

    let mut violations = Vec::new();
    for package in packages {
        let name = package["name"].as_str().unwrap_or_default();
        let Some((_, allowed)) = ALLOWED_DEPENDENCIES.iter().find(|(crate_name, _)| *crate_name == name) else {
            violations.push(format!("{name} is not assigned a layer in xtask"));
            continue;
        };
        for dependency in package["dependencies"].as_array().into_iter().flatten() {
            let dep = dependency["name"].as_str().unwrap_or_default();
            let is_dev = dependency["kind"].as_str() == Some("dev");
            let path = dependency["path"].as_str().unwrap_or_default();
            if path.contains("/guest/") {
                violations.push(format!("{name} depends on guest crate {dep}"));
            } else if dep == TEST_ONLY && !is_dev {
                violations.push(format!("{name} may depend on {dep} only as a dev-dependency"));
            } else if workspace.contains(&dep) && !is_dev && !allowed.contains(&dep) {
                violations.push(format!("{name} must not depend on {dep}"));
            }
        }
    }
    if violations.is_empty() {
        println!("layers ok: {} crates", packages.len());
        Ok(())
    } else {
        bail!("layer violations:\n  {}", violations.join("\n  "))
    }
}

/// Checks the Agent Skills in `skills/` and the plugin manifest: names match
/// their directories, descriptions are present and short, bodies stay under
/// the line limit, relative links resolve, and every hook kind has a skill.
fn skills(root: &Path) -> Result<()> {
    let plugin: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("plugin.json")).context("plugin.json is missing")?)
            .context("plugin.json is not JSON")?;
    let mut problems = Vec::new();
    for key in ["$schema", "name"] {
        if plugin[key].as_str().is_none_or(str::is_empty) {
            problems.push(format!("plugin.json: `{key}` is missing"));
        }
    }
    let dir = root.join("skills");
    let mut names = Vec::new();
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
        names.push(dir_name);
    }
    for kind in HOOK_KINDS {
        let name = format!("aw-{kind}-hooks");
        if !names.contains(&name) {
            problems.push(format!("no skill for {kind} hooks: add skills/{name}/SKILL.md"));
        }
    }
    if problems.is_empty() {
        println!("skills ok: {}", names.len());
        Ok(())
    } else {
        bail!("skill problems:\n  {}", problems.join("\n  "))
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
