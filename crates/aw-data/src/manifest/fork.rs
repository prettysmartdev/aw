//! What a fork of a manifest is made of (`aw --fork`): the copy's text and
//! lock file, which mean in the aw home what the originals mean where they
//! are, and its name.

use std::io;
use std::path::Path;
use std::str::FromStr;

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use super::{ADD_DIR, Manifest, PluginSource, SourceRef};
use crate::lock::Lockfile;

/// The file name of a manifest that is named by its directory.
const PROJECT_MANIFEST: &str = "aw.toml";
/// The most characters a manifest name may have.
const MAX_NAME: usize = 64;

/// Makes every relative path in the manifest `text` absolute against `dir`,
/// the directory the text's paths resolve against, so it means the same in
/// any directory: each hook's and plugin's `path`, the `host` of every `fs`
/// grant, `[aw.paths]` and `[aw.log] file`. A grant's `host` that starts
/// with `{cwd}` or `{home}` stays, and so does everything else, comments and
/// order included.
pub fn rebase_paths(text: &str, dir: &Path) -> io::Result<String> {
    let mut doc = document(text)?;
    let mut rebase = Rebase { dir, changed: false };
    let root = doc.as_table_mut();
    if let Some(aw) = root.get_mut("aw").and_then(Item::as_table_like_mut) {
        if let Some(paths) = aw.get_mut("paths").and_then(Item::as_table_like_mut) {
            rebase.path(paths, "state")?;
            rebase.path(paths, "data")?;
        }
        if let Some(log) = aw.get_mut("log").and_then(Item::as_table_like_mut) {
            rebase.path(log, "file")?;
        }
    }
    for hook in tables(root.get_mut("hook")) {
        rebase.path(hook, "path")?;
        rebase.grants(hook)?;
    }
    for plugin in tables(root.get_mut("plugin")) {
        rebase.path(plugin, "path")?;
        if let Some(hooks) = plugin.get_mut("hooks").and_then(Item::as_table_like_mut) {
            for (_, hook) in hooks.iter_mut() {
                if let Some(hook) = hook.as_table_like_mut() {
                    rebase.grants(hook)?;
                }
            }
        }
    }
    Ok(if rebase.changed {
        doc.to_string()
    } else {
        text.to_string()
    })
}

/// `lock`, whose pins name the sources of `manifest` as written, for the
/// text [`rebase_paths`] makes of it: the pins of local files name the
/// absolute paths.
pub fn rebase_pins(lock: &Lockfile, manifest: &Manifest) -> io::Result<Lockfile> {
    let mut rebased = lock.clone();
    for hook in &manifest.hooks {
        if let SourceRef::Path { written, .. } = &hook.source
            && let Some(digest) = lock.pin(&hook.name, written)
        {
            rebased.set(&hook.name, &absolute(written, manifest.dir())?, *digest);
        }
    }
    for plugin in &manifest.plugins {
        if let PluginSource::Path { written, .. } = &plugin.source {
            for (name, pin) in lock.plugin_pins() {
                if pin.source == *written {
                    rebased.set_plugin(name, &absolute(written, manifest.dir())?, pin.digest);
                }
            }
        }
    }
    Ok(rebased)
}

/// The manifest `text` with `[aw] forked_from` naming `source`, instead of
/// what it named.
pub fn set_forked_from(text: &str, source: &Path) -> io::Result<String> {
    let mut doc = document(text)?;
    let aw = doc
        .as_table_mut()
        .entry("aw")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| invalid("`aw` is not a table"))?;
    let source = utf8(source)?;
    match aw.get_mut("forked_from").and_then(Item::as_value_mut) {
        Some(value) => replace(value, source),
        None => {
            aw.insert("forked_from", toml_edit::value(source));
        }
    }
    Ok(doc.to_string())
}

/// The name of the next fork of the manifest at `path`:
/// `<base>-fork-<n>`, where `n` is one more than the highest in `existing`
/// for that base. The base is `name`, the manifest's name in the aw home,
/// else the file's name, or for an `aw.toml` its directory's; made a valid
/// manifest name, without the `-fork-<n>` of a manifest that is a fork.
pub fn fork_name(name: Option<&str>, path: &Path, existing: &[String]) -> String {
    let from_path = || {
        let part = if path.file_name().is_some_and(|name| name == PROJECT_MANIFEST) {
            path.parent().and_then(Path::file_name)
        } else {
            path.file_stem()
        };
        part.map(|part| part.to_string_lossy().into_owned()).unwrap_or_default()
    };
    let base: String = name
        .map_or_else(from_path, str::to_string)
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '-' | '_' => c,
            _ => '-',
        })
        .collect();
    let base = match fork_number(&base) {
        Some((base, _)) => base,
        None => &base,
    };
    let base = base.trim_start_matches(['-', '_']);
    let base = if base.is_empty() { "aw" } else { base };
    let numbered = |number: u64| {
        let ending = format!("-fork-{number}");
        let kept: String = base.chars().take(MAX_NAME - ending.len()).collect();
        format!("{kept}{ending}")
    };
    let highest = existing
        .iter()
        .filter_map(|name| fork_number(name).filter(|(_, number)| numbered(*number) == *name))
        .map(|(_, number)| number)
        .max()
        .unwrap_or(0);
    numbered(highest.saturating_add(1))
}

/// A fork's name, split into its base and its number.
fn fork_number(name: &str) -> Option<(&str, u64)> {
    let (base, number) = name.rsplit_once("-fork-")?;
    if !number.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((base, number.parse().ok()?))
}

struct Rebase<'a> {
    dir: &'a Path,
    changed: bool,
}

impl Rebase<'_> {
    /// Makes the path at `key` of `table` absolute.
    fn path(&mut self, table: &mut dyn TableLike, key: &str) -> io::Result<()> {
        let Some(value) = table.get_mut(key).and_then(Item::as_value_mut) else {
            return Ok(());
        };
        let Some(written) = value.as_str() else { return Ok(()) };
        let path = absolute(written, self.dir)?;
        if path != written {
            replace(value, &path);
            self.changed = true;
        }
        Ok(())
    }

    /// Makes the host directories of `hook`'s `fs` grants absolute.
    fn grants(&mut self, hook: &mut dyn TableLike) -> io::Result<()> {
        let fs = hook
            .get_mut("permissions")
            .and_then(Item::as_table_like_mut)
            .and_then(|permissions| permissions.get_mut("fs"));
        for grant in tables(fs) {
            let placeholder = grant
                .get("host")
                .and_then(Item::as_str)
                .is_some_and(|host| host == ADD_DIR || host.starts_with("{cwd}") || host.starts_with("{home}"));
            if !placeholder {
                self.path(grant, "host")?;
            }
        }
        Ok(())
    }
}

/// The tables of an array of tables, however it is written.
fn tables(item: Option<&mut Item>) -> Vec<&mut dyn TableLike> {
    match item {
        Some(Item::ArrayOfTables(tables)) => tables.iter_mut().map(|table| table as &mut dyn TableLike).collect(),
        Some(Item::Value(Value::Array(values))) => values
            .iter_mut()
            .filter_map(Value::as_inline_table_mut)
            .map(|table| table as &mut dyn TableLike)
            .collect(),
        _ => Vec::new(),
    }
}

/// Sets a value and keeps the comments and spaces around it.
fn replace(value: &mut Value, text: &str) {
    let decor = value.decor().clone();
    *value = Value::from(text);
    *value.decor_mut() = decor;
}

/// `written` against `dir`, as it is when it is absolute. A `..` stays: what
/// it means depends on the links on the way.
fn absolute(written: &str, dir: &Path) -> io::Result<String> {
    if Path::new(written).is_absolute() {
        return Ok(written.to_string());
    }
    let path: std::path::PathBuf = dir.join(written).components().collect();
    utf8(&path).map(str::to_string)
}

fn utf8(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| invalid(format!("{} is not valid UTF-8", path.display())))
}

fn document(text: &str) -> io::Result<DocumentMut> {
    DocumentMut::from_str(text).map_err(|error| invalid(error.message().to_string()))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::Digest;
    use crate::manifest::{HookKind, classify, validate_name};
    use crate::source::SourceFile;
    use crate::{AwHome, Defaults, ProcessEnv, ResolvedManifest};

    const TEXT: &str = r#"# My agent.
[aw]
manifest = 1
[aw.log]
file = "aw.log" # kept here
[aw.paths]
state = "state"
data = "/var/data"

# The tools.
[[hook]]
name = "fs"
kind = "tools"
path = "./build/fs.wasm" # built locally
config = { path = "notes", api_key = { env = "KEY" } }
permissions = { fs = [
  { host = "src", mode = "rw" }, # the sources
  { host = "{cwd}/x", guest = "/x" },
  { host = "{home}/y", guest = "/y" },
  { host = "{add-dir}" },
  { host = "/etc", guest = "/etc" },
] }

[[hook]]
name = "odd"
path = "{cwd}/odd.wasm"
[[hook.permissions.fs]]
host = "../shared"

[[hook]]
name = "llm"
source = "aw:model-anthropic@0.2"

[[plugin]]
path = "plugins/devtools"
permissions = { process = ["./bin/x"] }
hooks.lint.permissions.fs = [{ host = "." }]

[[plugin]]
name = "other"
"#;

    #[test]
    fn every_relative_path_becomes_absolute_and_the_rest_stays() {
        let rebased = rebase_paths(TEXT, Path::new("/p")).unwrap();
        let mut expected = TEXT.to_string();
        for (from, to) in [
            ("\"aw.log\"", "\"/p/aw.log\""),
            ("\"state\"", "\"/p/state\""),
            ("\"./build/fs.wasm\"", "\"/p/build/fs.wasm\""),
            ("\"src\"", "\"/p/src\""),
            ("\"{cwd}/odd.wasm\"", "\"/p/{cwd}/odd.wasm\""),
            ("\"../shared\"", "\"/p/../shared\""),
            ("\"plugins/devtools\"", "\"/p/plugins/devtools\""),
            ("\".\"", "\"/p\""),
        ] {
            assert_eq!(expected.matches(from).count(), 1, "{from}");
            expected = expected.replace(from, to);
        }
        assert_eq!(rebased, expected);
        assert_eq!(rebase_paths(&rebased, Path::new("/elsewhere")).unwrap(), rebased);
    }

    #[test]
    fn hooks_written_inline_are_rebased_too() {
        let text = "hook = [{ name = \"a\", path = \"a.wasm\", permissions = { fs = [{ host = \"b\" }] } }]\n\
                    [aw]\nmanifest = 1\npaths.state = \"s\"\n";
        let rebased = rebase_paths(text, Path::new("/p")).unwrap();
        assert!(rebased.contains("path = \"/p/a.wasm\""), "{rebased}");
        assert!(rebased.contains("host = \"/p/b\""), "{rebased}");
        assert!(rebased.contains("paths.state = \"/p/s\""), "{rebased}");
    }

    #[test]
    fn a_text_or_a_directory_that_cannot_be_written_is_an_error() {
        assert!(rebase_paths("[aw", Path::new("/p")).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let dir = Path::new(std::ffi::OsStr::from_bytes(b"/p\xff"));
            let error = rebase_paths(TEXT, dir).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn pins_follow_the_sources_they_name() {
        let manifest = Manifest::parse(SourceFile::new("/p/aw.toml", TEXT)).unwrap();
        let mut lock = Lockfile::default();
        let digest = |text: &str| Digest::of(text.as_bytes());
        lock.set("fs", "./build/fs.wasm", digest("fs"));
        lock.set("llm", "aw:model-anthropic@0.2", digest("llm"));
        lock.set("odd", "moved-since.wasm", digest("odd"));
        lock.set_plugin("devtools", "plugins/devtools", digest("devtools"));
        lock.set_plugin("other", "name:other", digest("other"));

        let rebased = rebase_pins(&lock, &manifest).unwrap();
        let text = rebase_paths(TEXT, Path::new("/p")).unwrap();
        let copy = Manifest::parse(SourceFile::new("/home/manifests/p-fork-1.toml", text)).unwrap();
        let pin = |name: &str| {
            let hook = copy.hooks.iter().find(|hook| hook.name == name).unwrap();
            rebased.pin(name, hook.source.written()).copied()
        };
        assert_eq!(pin("fs"), Some(digest("fs")));
        assert_eq!(pin("llm"), Some(digest("llm")));
        assert_eq!(pin("odd"), None, "a stale pin stays stale");
        let plugin = |name: &str, at: usize| rebased.plugin_pin(name, &copy.plugins[at].source.written()).copied();
        assert_eq!(plugin("devtools", 0), Some(digest("devtools")));
        assert_eq!(plugin("other", 1), Some(digest("other")));
    }

    #[test]
    fn forked_from_is_added_and_replaced() {
        let text = "[aw]\nmanifest = 1\n\n# The tools.\n[[hook]]\nname = \"a\"\npath = \"a.wasm\"\n";
        let first = set_forked_from(text, Path::new("/p/aw.toml")).unwrap();
        assert_eq!(
            first,
            text.replace("manifest = 1\n", "manifest = 1\nforked_from = \"/p/aw.toml\"\n")
        );
        let manifest = Manifest::parse(SourceFile::new("/h/a.toml", first.clone())).unwrap();
        assert_eq!(manifest.forked_from.as_deref(), Some(Path::new("/p/aw.toml")));
        let second = set_forked_from(&first, Path::new("/h/a.toml")).unwrap();
        assert_eq!(second, first.replace("/p/aw.toml", "/h/a.toml"));
    }

    /// A copy in another directory, with paths written relative, settings,
    /// aliases, a plugin and pins, is the same agent.
    #[test]
    fn a_rebased_copy_classifies_as_no_change() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let project = root.join("proj");
        for sub in ["proj/src", "proj/plug", "home/manifests"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        std::fs::write(
            project.join("plug/plugin.json"),
            r#"{"$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", "name": "devtools"}"#,
        )
        .unwrap();
        let text = r#"[aw]
manifest = 1
defaults = false
[aw.log]
file = "aw.log"
[aw.paths]
state = "state"
[aw.aliases]
effort = "gate.effort"
[[hook]]
name = "gate"
kind = "gate"
path = "gate.wasm"
settings.effort = { runtime = false }
[[hook]]
name = "driver"
kind = "driver"
path = "driver.wasm"
[[hook]]
name = "tools"
kind = "tools"
path = "./tools.wasm"
config = { file = "mcp.json", key = { env = "KEY" } }
permissions = { fs = [{ host = "src" }, { host = "{cwd}", guest = "/cwd" }], process = ["git"] }
[[plugin]]
path = "plug"
"#;
        let env = ProcessEnv::new(&project)
            .with_var("AW_HOME", root.join("home").to_str().unwrap())
            .with_var("KEY", "k");
        let home = AwHome::resolve(&env).unwrap();
        let source = project.join("aw.toml");
        let mut lock = Lockfile::default();
        lock.set("tools", "./tools.wasm", Digest::of(b"tools"));
        let kinds = [
            ("gate".to_string(), vec![HookKind::Gate]),
            ("driver".to_string(), vec![HookKind::Driver]),
            ("tools".to_string(), vec![HookKind::Tools]),
        ]
        .into_iter()
        .collect();
        let resolve = |path: &Path, text: &str, lock: &Lockfile| {
            let manifest = Manifest::parse(SourceFile::new(path, text)).unwrap();
            let mut resolved = ResolvedManifest::builder(manifest, &env, &home)
                .defaults(Defaults::new(Vec::new()))
                .directory(&project)
                .build()
                .unwrap();
            resolved.pin(lock);
            resolved.bind_kinds(&kinds).unwrap();
            resolved
        };
        let before = resolve(&source, text, &lock);
        let copy = set_forked_from(&rebase_paths(text, &project).unwrap(), &source).unwrap();
        let pins = rebase_pins(&lock, &Manifest::parse(SourceFile::new(&source, text)).unwrap()).unwrap();
        let after = resolve(&home.manifest_path("proj-fork-1"), &copy, &pins);

        let same = classify(&before, &after);
        assert!(same.is_empty(), "{:?} {:?}", same.changes, same.restart);
        assert!(same.hooks.is_empty(), "{:?}", same.hooks);
        assert_eq!(before.plugins(), after.plugins());
        assert_eq!(before.referenced_files(), after.referenced_files());
        let tools = |manifest: &ResolvedManifest| manifest.digest_of(manifest.hook("tools").unwrap());
        assert_eq!(tools(&after), Some(Digest::of(b"tools")));

        // A component added beside the source is still in the manifest's
        // directory, and one beside the copy is not.
        let added = |path: &str| {
            let text = format!("{copy}[[hook]]\nname = \"new\"\nkind = \"tools\"\npath = \"{path}\"\n");
            let after = resolve(&home.manifest_path("proj-fork-1"), &text, &pins);
            classify(&before, &after).is_widening()
        };
        assert!(!added(project.join("sub/new.wasm").to_str().unwrap()));
        assert!(added("new.wasm"));
    }

    #[test]
    fn fork_names_count_up_for_their_base() {
        let next = |name: Option<&str>, path: &str, existing: &[&str]| {
            let existing: Vec<String> = existing.iter().map(ToString::to_string).collect();
            let fork = fork_name(name, Path::new(path), &existing);
            assert!(validate_name(&fork).is_ok(), "{fork}");
            fork
        };
        assert_eq!(next(None, "/src/proj/aw.toml", &[]), "proj-fork-1");
        assert_eq!(
            next(Some("work"), "/h/work.toml", &["work", "work-fork-2"]),
            "work-fork-3"
        );
        assert_eq!(next(Some("aw"), "/h/manifests/aw.toml", &[]), "aw-fork-1");
        assert_eq!(next(None, "/src/proj/other.toml", &["proj-fork-4"]), "other-fork-1");
        // A fork of a fork is the next one of the same base.
        let forks = ["proj-fork-1", "proj-fork-10", "proj-fork-01", "proj-fork-x"];
        assert_eq!(next(Some("proj-fork-1"), "/h/proj-fork-1.toml", &forks), "proj-fork-11");
        // Names no manifest can have.
        assert_eq!(next(None, "/src/My Project.v2/aw.toml", &[]), "my-project-v2-fork-1");
        assert_eq!(next(None, "/src/.config/aw.toml", &[]), "config-fork-1");
        assert_eq!(next(None, "/src/日本/aw.toml", &[]), "aw-fork-1");
        assert_eq!(next(None, "/aw.toml", &["aw-fork-1"]), "aw-fork-2");
        // Cut to fit, and still counted.
        let long = "a".repeat(80);
        let first = next(None, &format!("/{long}/aw.toml"), &[]);
        assert_eq!(first, format!("{}-fork-1", "a".repeat(57)));
        let second = next(None, &format!("/{long}/aw.toml"), &[&first]);
        assert_eq!(second, format!("{}-fork-2", "a".repeat(57)));
        let last = format!("aw-fork-{}", u64::MAX);
        assert_eq!(next(None, "/aw.toml", &[&last]), last);
    }
}
