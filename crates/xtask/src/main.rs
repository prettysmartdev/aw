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

/// The host crates and the workspace crates each may depend on. Layers depend
/// only downward (`aspec/architecture/grand-architecture.md`).
const ALLOWED_DEPENDENCIES: &[(&str, &[&str])] = &[
    ("aw-data", &[]),
    ("aw-engine", &["aw-data"]),
    ("aw-command", &["aw-data", "aw-engine", "aw-test"]),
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
        _ => bail!("usage: cargo run -p xtask -- <wit-check|layers>"),
    }
}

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
