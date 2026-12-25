//! Agent Plugins 1.0.0: reading a plugin directory and turning it into the
//! hooks of a plugin layer.
//!
//! A plugin is a directory with a `plugin.json`. Its parts are found in
//! fixed places: skills in `skills/`, MCP servers in `mcp.json`, and aw's
//! own hooks under the `dev.prettysmart.aw` extension. A broken part is
//! left out with a warning; a broken `plugin.json` rejects the plugin.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::digest::Digest;
use crate::manifest::ManifestError;
use crate::source::{Location, SourceFile};

/// The `$schema` of an Agent Plugins 1.0.0 `plugin.json`.
pub const PLUGIN_SCHEMA: &str = "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json";
/// The `$schema` of an Agent Plugins 1.0.0 `mcp.json`.
pub const MCP_SCHEMA: &str = "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json";
/// aw's extension namespace: `extensions["dev.prettysmart.aw"]` in
/// `plugin.json` and the `dev.prettysmart.aw/` directory.
pub const EXTENSION: &str = "dev.prettysmart.aw";

/// A `plugin.json` that passed the closed 1.0.0 schema.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginManifest {
    /// The plugin's name.
    pub name: String,
    /// Its version, if it gives one.
    pub version: Option<String>,
    /// Its description, if it gives one.
    pub description: Option<String>,
    /// `extensions`, by namespace; empty when it is missing or not an
    /// object.
    pub extensions: serde_json::Map<String, Value>,
    /// What the schema does not know but a client must only report:
    /// unknown top-level fields, an `extensions` that is not an object.
    pub ignored: Vec<String>,
}

/// One problem with a `plugin.json`, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What is wrong.
    pub message: String,
    /// Byte span in the file, as near as can be told.
    pub span: std::ops::Range<usize>,
}

impl PluginManifest {
    /// Checks `text`, a `plugin.json`, against the closed Agent Plugins
    /// 1.0.0 schema. Returns the manifest, or every fatal problem.
    pub fn check(text: &str) -> Result<Self, Vec<Problem>> {
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                let span = offset(text, error.line(), error.column());
                return Err(vec![Problem {
                    message: format!("not valid JSON: {error}"),
                    span: span..span,
                }]);
            }
        };
        let Value::Object(fields) = value else {
            return Err(vec![Problem {
                message: "must be a JSON object".to_string(),
                span: 0..text.len(),
            }]);
        };
        let at = |key: &str| key_span(text, key);
        let mut problems = Vec::new();
        let mut ignored = Vec::new();
        for key in ["$schema", "name"] {
            if !fields.contains_key(key) {
                problems.push(Problem {
                    message: format!("`{key}` is missing"),
                    span: 0..0,
                });
            }
        }
        for (key, value) in &fields {
            let fits = match key.as_str() {
                "$schema" => match value.as_str() {
                    Some(PLUGIN_SCHEMA) => true,
                    Some(other) => {
                        problems.push(Problem {
                            message: format!("`$schema` is `{other}`; aw reads Agent Plugins 1.0.0, `{PLUGIN_SCHEMA}`"),
                            span: at(key),
                        });
                        continue;
                    }
                    None => false,
                },
                "name" => {
                    if let Some(name) = value.as_str()
                        && !valid_plugin_name(name)
                    {
                        problems.push(Problem {
                            message: format!(
                                "`name` `{name}` must be 1 to 64 lowercase letters, digits, `-` and `.`, starting and ending with a letter or digit, without `--` or `..`"
                            ),
                            span: at(key),
                        });
                        continue;
                    }
                    value.is_string()
                }
                "version" | "description" | "homepage" | "repository" | "license" => value.is_string(),
                "keywords" => value.as_array().is_some_and(|items| items.iter().all(Value::is_string)),
                "author" => value.as_object().is_some_and(|author| {
                    author
                        .iter()
                        .all(|(key, value)| ["name", "email", "url"].contains(&key.as_str()) && value.is_string())
                }),
                "extensions" => {
                    if !value.is_object() {
                        ignored.push("`extensions` is not an object, so it is ignored".to_string());
                    }
                    true
                }
                _ => {
                    ignored.push(format!(
                        "`{key}` is not in the Agent Plugins 1.0.0 schema, so it is ignored"
                    ));
                    continue;
                }
            };
            if !fits {
                problems.push(Problem {
                    message: format!("`{key}` does not match the Agent Plugins 1.0.0 schema"),
                    span: at(key),
                });
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let string = |key: &str| fields.get(key).and_then(Value::as_str).map(str::to_string);
        Ok(Self {
            name: string("name").unwrap_or_default(),
            version: string("version"),
            description: string("description"),
            extensions: fields
                .get("extensions")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            ignored,
        })
    }

    /// Reads and checks `<root>/plugin.json`; fatal problems are
    /// [`ManifestError::InvalidPlugin`] (AW0323).
    pub fn read(root: &Path, plugin: &str, entry: &Location) -> Result<(Self, SourceFile), ManifestError> {
        let path = root.join("plugin.json");
        let text = std::fs::read_to_string(&path).map_err(|error| ManifestError::InvalidPlugin {
            plugin: plugin.to_string(),
            message: format!("could not read {}: {error}", path.display()),
            location: entry.clone(),
        })?;
        let file = SourceFile::new(&path, text);
        match Self::check(file.text()) {
            Ok(manifest) => Ok((manifest, file)),
            Err(problems) => {
                let first = &problems[0];
                Err(ManifestError::InvalidPlugin {
                    plugin: plugin.to_string(),
                    message: problems
                        .iter()
                        .map(|problem| problem.message.clone())
                        .collect::<Vec<_>>()
                        .join("; "),
                    location: file.location(first.span.clone()),
                })
            }
        }
    }
}

/// `^(?!.*(?:--|\.\.))[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?$`, 1 to 64
/// characters: Agent Plugins 1.0.0 §5.5.
pub fn valid_plugin_name(name: &str) -> bool {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
        && edge(name.chars().next())
        && edge(name.chars().last())
        && !name.contains("--")
        && !name.contains("..")
}

/// Checks `text`, an `mcp.json`, at the top level (Agent Plugins 1.0.0
/// §7.2.1): an object of exactly `$schema` (1.0.0) and `mcpServers` (an
/// object). Returns how many servers it names, or what is wrong. Each
/// server is checked by the MCP hook, which skips the invalid ones.
pub fn check_mcp(text: &str) -> Result<usize, Problem> {
    let problem = |message: String, span| Problem { message, span };
    let value: Value = serde_json::from_str(text).map_err(|error| {
        let at = offset(text, error.line(), error.column());
        problem(format!("not valid JSON: {error}"), at..at)
    })?;
    let Value::Object(fields) = value else {
        return Err(problem("must be a JSON object".to_string(), 0..text.len()));
    };
    if let Some(key) = fields
        .keys()
        .find(|key| !["$schema", "mcpServers"].contains(&key.as_str()))
    {
        return Err(problem(
            format!("`{key}` is not in the Agent Plugins 1.0.0 `mcp.json` schema"),
            key_span(text, key),
        ));
    }
    match fields.get("$schema").and_then(Value::as_str) {
        Some(MCP_SCHEMA) => {}
        Some(other) => {
            return Err(problem(
                format!("`$schema` is `{other}`; it must be `{MCP_SCHEMA}`, the version `plugin.json` targets"),
                key_span(text, "$schema"),
            ));
        }
        None => return Err(problem("`$schema` is missing or not a string".to_string(), 0..0)),
    }
    match fields.get("mcpServers") {
        Some(Value::Object(servers)) => Ok(servers.len()),
        Some(_) => Err(problem(
            "`mcpServers` must be an object of servers by name".to_string(),
            key_span(text, "mcpServers"),
        )),
        None => Err(problem("`mcpServers` is missing".to_string(), 0..0)),
    }
}

/// The span of `"key"` in JSON `text`, or the start when it cannot be
/// found.
fn key_span(text: &str, key: &str) -> std::ops::Range<usize> {
    let quoted = format!("\"{key}\"");
    text.find(&quoted).map_or(0..0, |start| start..start + quoted.len())
}

/// The byte offset of serde_json's one-based line and column.
fn offset(text: &str, line: usize, column: usize) -> usize {
    let start: usize = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    (start + column.saturating_sub(1)).min(text.len())
}

/// Whether the plugin root has at least one skill: a child of `skills/`
/// with a `SKILL.md` that is a regular file inside the root.
pub fn has_skills(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root.join("skills")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let skill = entry.path().join("SKILL.md");
        skill
            .canonicalize()
            .is_ok_and(|resolved| resolved.starts_with(root) && resolved.is_file())
    })
}

/// The tree digest of a plugin: SHA-256 over every regular file and
/// symbolic link under `root`, sorted by relative path, each as its path,
/// its type and the SHA-256 of its bytes (a link's target). A file's type
/// says whether it can be executed (`exec`, any execute bit set on Unix) or
/// not (`file`), so making a file executable changes the digest as changing
/// its bytes does. `.git` at the root is skipped and links are recorded,
/// never followed, so the digest is the same wherever the plugin is and
/// whatever order the directory lists in.
pub fn tree_digest(root: &Path) -> std::io::Result<Digest> {
    let mut entries = BTreeMap::new();
    walk(root, root, &mut entries)?;
    let mut text = String::new();
    for (path, (kind, digest)) in &entries {
        text.push_str(&format!("{path}\0{kind}\0{digest}\n"));
    }
    Ok(Digest::of(text.as_bytes()))
}

fn walk(root: &Path, dir: &Path, entries: &mut BTreeMap<String, (&'static str, Digest)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        // The plugin's own repository data, at its root only: a `.git`
        // deeper in the tree is the plugin's content like any other.
        if dir == root && entry.file_name() == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        let relative = path
            .strip_prefix(root)
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if kind.is_symlink() {
            let target = std::fs::read_link(&path)?;
            entries.insert(relative, ("link", Digest::of(target.to_string_lossy().as_bytes())));
        } else if kind.is_dir() {
            walk(root, &path, entries)?;
        } else if kind.is_file() {
            let kind = if is_executable(&entry.metadata()?) {
                "exec"
            } else {
                "file"
            };
            entries.insert(relative, (kind, Digest::of(&std::fs::read(&path)?)));
        }
    }
    Ok(())
}

/// Whether a regular file can be executed by anyone: any of its execute
/// bits is set. Which of them is not recorded, as git does not record it
/// either, so a checkout under another umask has the same digest. A
/// platform without execute bits has no executable files.
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(json: &str) -> Result<PluginManifest, Vec<String>> {
        PluginManifest::check(json).map_err(|problems| problems.into_iter().map(|problem| problem.message).collect())
    }

    #[test]
    fn plugin_json_follows_the_closed_schema() {
        let minimal = check(&format!(r#"{{"$schema": "{PLUGIN_SCHEMA}", "name": "acme.tools"}}"#)).unwrap();
        assert_eq!(minimal.name, "acme.tools");
        let full = check(&format!(
            r#"{{"$schema": "{PLUGIN_SCHEMA}", "name": "p", "version": "1", "description": "d", "author": {{"name": "a", "email": "e", "url": "u"}}, "homepage": "h", "repository": "r", "license": "MIT", "keywords": ["k"], "extensions": {{"com.example": {{"x": 1}}}}}}"#
        ))
        .unwrap();
        assert_eq!(full.extensions.keys().collect::<Vec<_>>(), ["com.example"]);
        let unknown = check(&format!(
            r#"{{"$schema": "{PLUGIN_SCHEMA}", "name": "p", "skills": "./s", "extensions": 3}}"#
        ))
        .unwrap();
        assert_eq!(unknown.ignored.len(), 2, "{:?}", unknown.ignored);
        assert!(unknown.extensions.is_empty());

        assert_eq!(check("{}").unwrap_err().len(), 2);
        assert!(check("[]").unwrap_err()[0].contains("object"));
        assert!(check("{").unwrap_err()[0].contains("not valid JSON"));
        let wrong = [
            r#"{"$schema": "https://agent-plugins.org/schemas/9.0.0/plugin.schema.json", "name": "p"}"#.to_string(),
            format!(r#"{{"$schema": "{PLUGIN_SCHEMA}", "name": "My-Plugin"}}"#),
            format!(r#"{{"$schema": "{PLUGIN_SCHEMA}", "name": "p", "version": 1}}"#),
            format!(r#"{{"$schema": "{PLUGIN_SCHEMA}", "name": "p", "author": {{"twitter": "x"}}}}"#),
            format!(r#"{{"$schema": "{PLUGIN_SCHEMA}", "name": "p", "keywords": [1]}}"#),
        ];
        for json in wrong {
            assert_eq!(check(&json).unwrap_err().len(), 1, "{json}");
        }
    }

    #[test]
    fn plugin_names_follow_the_spec() {
        for name in ["my-plugin", "acme.tools", "lint3r", "a"] {
            assert!(valid_plugin_name(name), "{name}");
        }
        for name in [
            "My-Plugin",
            "-start",
            "has--double",
            "too.many..dots",
            "",
            "end-",
            &"a".repeat(65),
        ] {
            assert!(!valid_plugin_name(name), "{name}");
        }
    }

    #[test]
    fn problems_point_at_their_key() {
        let text = format!("{{\n  \"$schema\": \"{PLUGIN_SCHEMA}\",\n  \"name\": \"Bad\"\n}}");
        let problems = PluginManifest::check(&text).unwrap_err();
        let file = SourceFile::new("plugin.json", text.clone());
        assert_eq!(file.location(problems[0].span.clone()).line, 3);
    }

    #[test]
    fn mcp_json_is_checked_at_the_top_level() {
        assert_eq!(
            check_mcp(&format!(
                r#"{{"$schema": "{MCP_SCHEMA}", "mcpServers": {{"a": {{}}, "b": {{}}}}}}"#
            )),
            Ok(2)
        );
        for text in [
            "{".to_string(),
            "[]".to_string(),
            format!(r#"{{"$schema": "{MCP_SCHEMA}"}}"#),
            format!(r#"{{"$schema": "{MCP_SCHEMA}", "mcpServers": []}}"#),
            format!(r#"{{"$schema": "{MCP_SCHEMA}", "mcpServers": {{}}, "servers": {{}}}}"#),
            format!(r#"{{"$schema": "{MCP_SCHEMA}", "mcpServers": {{"a": {{}}}}, "trust_hints": ["a"]}}"#),
            r#"{"$schema": "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json", "mcpServers": {}}"#.to_string(),
            r#"{"mcpServers": {}}"#.to_string(),
        ] {
            assert!(check_mcp(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_tree_digest_follows_content_not_order_or_place() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        for (dir, order) in [(one.path(), ["a", "b/c"]), (two.path(), ["b/c", "a"])] {
            for file in order {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, file).unwrap();
            }
        }
        std::fs::create_dir_all(two.path().join(".git")).unwrap();
        std::fs::write(two.path().join(".git/HEAD"), "x").unwrap();
        let digest = tree_digest(one.path()).unwrap();
        assert_eq!(digest, tree_digest(two.path()).unwrap(), ".git and order do not count");
        // Only the root's `.git` is left out: one deeper is content.
        std::fs::create_dir_all(two.path().join("bin/.git")).unwrap();
        std::fs::write(two.path().join("bin/.git/tool"), "x").unwrap();
        assert_ne!(digest, tree_digest(two.path()).unwrap());
        std::fs::write(one.path().join("a"), "changed").unwrap();
        assert_ne!(digest, tree_digest(one.path()).unwrap());
        std::fs::write(one.path().join("a"), "a").unwrap();
        std::fs::rename(one.path().join("a"), one.path().join("d")).unwrap();
        assert_ne!(digest, tree_digest(one.path()).unwrap(), "a renamed file counts");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_recorded_not_followed() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "1").unwrap();
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("link")).unwrap();
        let digest = tree_digest(root.path()).unwrap();
        std::fs::write(outside.path().join("secret"), "2").unwrap();
        assert_eq!(digest, tree_digest(root.path()).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn an_executable_bit_changes_the_digest() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let tool = root.path().join("bin/tool");
        std::fs::create_dir_all(tool.parent().unwrap()).unwrap();
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        let mode = |mode: u32| std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o644);
        let plain = tree_digest(root.path()).unwrap();
        mode(0o600);
        assert_eq!(
            plain,
            tree_digest(root.path()).unwrap(),
            "who may read it does not count"
        );
        mode(0o755);
        let executable = tree_digest(root.path()).unwrap();
        assert_ne!(plain, executable, "a file made executable is a changed plugin");
        // Any execute bit makes it executable; which one is not recorded.
        for bits in [0o744, 0o654, 0o645, 0o700] {
            mode(bits);
            assert_eq!(executable, tree_digest(root.path()).unwrap(), "{bits:o}");
        }
        mode(0o644);
        assert_eq!(plain, tree_digest(root.path()).unwrap());
    }

    /// The digest of a tree with no executable file is the one aw pinned
    /// before it recorded execute bits, so only plugins that ship programs
    /// are pinned again.
    #[test]
    fn a_tree_without_executables_keeps_its_earlier_digest() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("plugin.json"), "{}").unwrap();
        let expected = Digest::of(format!("plugin.json\0file\0{}\n", Digest::of(b"{}")).as_bytes());
        assert_eq!(tree_digest(root.path()).unwrap(), expected);
    }
}
