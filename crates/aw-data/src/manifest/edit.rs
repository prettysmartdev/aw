//! Structured edits to a manifest file, written with `toml_edit` so its
//! comments, blank lines and the order of its entries survive.
//!
//! An edit only changes text: [`edit`] applies a batch to the file's text
//! and says which hooks it touched. Whether the result loads, and what it
//! changes for a running agent, is the manifest parser's and
//! [`super::classify`]'s to say, exactly as for a file a person saved.

use std::path::PathBuf;
use std::str::FromStr;

use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

use super::ManifestError;
use crate::source::SourceFile;

/// One change to a manifest file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Edit {
    /// Adds a whole `[[hook]]` table, written as TOML with or without its
    /// `[[hook]]` header, at `position` among the file's hooks (last when
    /// none).
    AddHook {
        /// The table.
        toml: String,
        /// Where it goes.
        position: Option<Position>,
    },
    /// Removes the file's entry of this name. A hook of a layer below
    /// (the defaults) is removed through `[aw] remove`, and so is the one
    /// an entry with `replace = true` replaced.
    RemoveHook(String),
    /// Sets one key of a hook's `config` to a TOML value; text that is not
    /// one is taken as a string.
    SetConfig {
        /// The hook.
        hook: String,
        /// The config key.
        key: String,
        /// The value.
        value: String,
    },
    /// Removes one key of a hook's `config`.
    UnsetConfig {
        /// The hook.
        hook: String,
        /// The config key.
        key: String,
    },
    /// Replaces a hook's `permissions` table; an empty one removes it.
    SetPermissions {
        /// The hook.
        hook: String,
        /// The table, inline (`{ http = [...] }`) or as its keys.
        toml: String,
    },
    /// Replaces a hook's `limits` table; an empty one removes it.
    SetLimits {
        /// The hook.
        hook: String,
        /// The table, inline or as its keys.
        toml: String,
    },
    /// Moves a hook among the file's hooks.
    MoveHook {
        /// The hook.
        hook: String,
        /// Where it goes.
        position: Position,
    },
    /// Sets `stack` or `uses` on a hook: `stack = "main"` and an empty
    /// `uses` remove the key.
    SetBinding {
        /// The hook.
        hook: String,
        /// `stack = "…"`, `uses = { … }` or both.
        toml: String,
    },
}

/// Where a hook goes among the file's `[[hook]]` entries.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Position {
    /// Before every other hook.
    First,
    /// After every other hook.
    Last,
    /// Just before the named hook.
    Before(String),
    /// Just after the named hook.
    After(String),
}

impl Edit {
    /// The edit's name, as the WIT names it: `add-hook`.
    pub fn name(&self) -> &'static str {
        match self {
            Edit::AddHook { .. } => "add-hook",
            Edit::RemoveHook(_) => "remove-hook",
            Edit::SetConfig { .. } => "set-config",
            Edit::UnsetConfig { .. } => "unset-config",
            Edit::SetPermissions { .. } => "set-permissions",
            Edit::SetLimits { .. } => "set-limits",
            Edit::MoveHook { .. } => "move-hook",
            Edit::SetBinding { .. } => "set-binding",
        }
    }
}

/// A batch of edits, applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edited {
    /// The file's new text.
    pub text: String,
    /// Every hook an edit touched, by name, each once: the entries edited,
    /// added, removed or moved. A hook a position names is not touched.
    pub targets: Vec<String>,
}

/// Applies `edits`, in order, to the manifest `file`, whose layers below
/// have the hooks `below`. All or nothing: the first edit that does not
/// apply is the error, with its location inside its own TOML when it has
/// one.
pub fn edit(file: &SourceFile, edits: &[Edit], below: &[String]) -> Result<Edited, ManifestError> {
    let mut doc = DocumentMut::from_str(file.text()).map_err(|error| ManifestError::Syntax {
        message: error.message().to_string(),
        location: file.location(error.span().unwrap_or(0..0)),
    })?;
    let mut targets: Vec<String> = Vec::new();
    let mut relayout = false;
    for (index, edit) in edits.iter().enumerate() {
        let fragment =
            |text: &str| SourceFile::new(PathBuf::from(format!("edit {} ({})", index + 1, edit.name())), text);
        let mut target = |name: &str| {
            if !targets.iter().any(|known| known == name) {
                targets.push(name.to_string());
            }
        };
        match edit {
            Edit::AddHook { toml, position } => {
                let file = fragment(toml);
                let table = hook_table(&file)?;
                if let Some(name) = table.get("name").and_then(Item::as_str) {
                    target(name);
                }
                let hooks = hooks_mut(&mut doc)?;
                let at = index_of(hooks, edit, position.as_ref().unwrap_or(&Position::Last), below)?;
                insert(hooks, at, table);
                relayout = true;
            }
            Edit::RemoveHook(name) => {
                target(name);
                let hooks = hooks_mut(&mut doc)?;
                let found = find(hooks, name);
                let replaced = found
                    .and_then(|at| hooks.get(at))
                    .and_then(|table| table.get("replace"))
                    .and_then(Item::as_bool)
                    .unwrap_or(false);
                match found {
                    Some(at) => {
                        hooks.remove(at);
                        if replaced {
                            remove_below(&mut doc, name)?;
                        }
                    }
                    None if below.iter().any(|known| known == name) => remove_below(&mut doc, name)?,
                    None => return Err(not_in_file(&doc, edit, name, below)),
                }
            }
            Edit::SetConfig { hook, key, value } => {
                target(hook);
                let value = config_value(value);
                let entry = entry_mut(&mut doc, edit, hook, below)?;
                let config = entry
                    .entry("config")
                    .or_insert_with(|| Item::Value(Value::InlineTable(InlineTable::new())));
                let table = config
                    .as_table_like_mut()
                    .ok_or_else(|| invalid(&fragment(""), format!("hook `{hook}`'s config is not a table")))?;
                table.insert(key, Item::Value(value));
            }
            Edit::UnsetConfig { hook, key } => {
                target(hook);
                let entry = entry_mut(&mut doc, edit, hook, below)?;
                let empty = match entry.get_mut("config").and_then(Item::as_table_like_mut) {
                    Some(config) => {
                        config.remove(key);
                        config.is_empty()
                    }
                    None => false,
                };
                if empty {
                    entry.remove("config");
                }
            }
            Edit::SetPermissions { hook, toml } | Edit::SetLimits { hook, toml } => {
                target(hook);
                let key = match edit {
                    Edit::SetPermissions { .. } => "permissions",
                    _ => "limits",
                };
                let table = inline_table(&fragment(toml))?;
                let entry = entry_mut(&mut doc, edit, hook, below)?;
                replace_table(entry, key, table);
            }
            Edit::MoveHook { hook, position } => {
                target(hook);
                let hooks = hooks_mut(&mut doc)?;
                let Some(from) = find(hooks, hook) else {
                    return Err(not_in_file(&doc, edit, hook, below));
                };
                let table = hooks.remove(from);
                let at = index_of(hooks, edit, position, below);
                let hooks = hooks_mut(&mut doc)?;
                match at {
                    Ok(at) => insert(hooks, at, table),
                    Err(error) => {
                        insert(hooks, from, table);
                        return Err(error);
                    }
                }
                relayout = true;
            }
            Edit::SetBinding { hook, toml } => {
                target(hook);
                let file = fragment(toml);
                let table = inline_table(&file)?;
                if let Some((key, _)) = table.iter().find(|(key, _)| !matches!(*key, "stack" | "uses")) {
                    return Err(invalid(
                        &file,
                        format!("`{key}` is not a binding; set only `stack` and `uses`"),
                    ));
                }
                let entry = entry_mut(&mut doc, edit, hook, below)?;
                for (key, value) in table.iter() {
                    let unset = match value {
                        Value::String(stack) => key == "stack" && stack.value() == "main",
                        Value::InlineTable(uses) => uses.is_empty(),
                        _ => false,
                    };
                    if unset {
                        entry.remove(key);
                    } else {
                        let mut value = value.clone();
                        value.decor_mut().clear();
                        entry.insert(key, Item::Value(value));
                    }
                }
            }
        }
    }
    if relayout {
        lay_out_hooks(&mut doc);
    }
    Ok(Edited {
        text: doc.to_string(),
        targets,
    })
}

fn invalid(file: &SourceFile, message: String) -> ManifestError {
    ManifestError::Invalid {
        message,
        location: file.location(0..file.text().len().min(1)),
    }
}

/// A fragment's TOML, parsed, its syntax errors located in it.
fn parse_fragment(file: &SourceFile) -> Result<DocumentMut, ManifestError> {
    DocumentMut::from_str(file.text()).map_err(|error| ManifestError::Syntax {
        message: error.message().trim_end().to_string(),
        location: file.location(error.span().unwrap_or(0..0)),
    })
}

/// The one `[[hook]]` table of an `add-hook` fragment, with or without
/// its header.
fn hook_table(file: &SourceFile) -> Result<Table, ManifestError> {
    let doc = parse_fragment(file)?;
    let mut root = doc.as_table().clone();
    let mut table = match root.remove("hook") {
        Some(Item::ArrayOfTables(mut hooks)) if hooks.len() == 1 && root.is_empty() => hooks.remove(0),
        Some(Item::ArrayOfTables(_)) => {
            return Err(invalid(
                file,
                "give exactly one `[[hook]]` table and nothing else".to_string(),
            ));
        }
        Some(Item::Table(tables)) => {
            // `[hook.config]` without the `[[hook]]` header above it: the
            // hook's own tables, as they are written under the header. A
            // hook entry has no `hook` key, so nothing else is meant.
            for (key, item) in tables {
                if root.contains_key(&key) {
                    return Err(invalid(file, format!("`{key}` is given twice")));
                }
                root.insert(&key, item);
            }
            root
        }
        Some(item) => {
            // `hook = …` as a key of the table itself.
            root.insert("hook", item);
            root
        }
        None => root,
    };
    table.set_implicit(false);
    table.set_dotted(false);
    // A blank line before the new entry, then its own comments.
    let prefix = table
        .decor()
        .prefix()
        .and_then(|prefix| prefix.as_str())
        .unwrap_or_default()
        .to_string();
    if !prefix.starts_with('\n') {
        table.decor_mut().set_prefix(format!("\n{prefix}"));
    }
    Ok(table)
}

/// A fragment that is one table: `{ http = ["a:443"] }`, or its keys,
/// `http = ["a:443"]`.
fn inline_table(file: &SourceFile) -> Result<InlineTable, ManifestError> {
    let text = file.text().trim();
    let mut table = if text.starts_with('{') {
        match Value::from_str(text) {
            Ok(Value::InlineTable(table)) => table,
            Ok(_) => return Err(invalid(file, "expected a table".to_string())),
            Err(error) => {
                return Err(ManifestError::Syntax {
                    message: error.message().trim_end().to_string(),
                    location: file.location(error.span().unwrap_or(0..0)),
                });
            }
        }
    } else {
        parse_fragment(file)?.as_table().clone().into_inline_table()
    };
    table.fmt();
    table.decor_mut().clear();
    Ok(table)
}

/// A config value: TOML when it parses as one, else the text as a string.
fn config_value(text: &str) -> Value {
    let mut value = Value::from_str(text.trim()).unwrap_or_else(|_| Value::from(text));
    value.decor_mut().clear();
    value
}

/// The file's `[[hook]]` entries, created when there are none.
fn hooks_mut(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables, ManifestError> {
    let item = doc
        .as_table_mut()
        .entry("hook")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
    match item {
        Item::ArrayOfTables(hooks) => Ok(hooks),
        _ => Err(ManifestError::Invalid {
            message: "`hook` must be an array of `[[hook]]` tables".to_string(),
            location: SourceFile::new("aw.toml", "").location(0..0),
        }),
    }
}

fn find(hooks: &ArrayOfTables, name: &str) -> Option<usize> {
    hooks
        .iter()
        .position(|table| table.get("name").and_then(Item::as_str) == Some(name))
}

fn names(doc: &DocumentMut) -> Vec<String> {
    match doc.get("hook") {
        Some(Item::ArrayOfTables(hooks)) => hooks
            .iter()
            .filter_map(|table| table.get("name").and_then(Item::as_str))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn not_in_file(doc: &DocumentMut, edit: &Edit, hook: &str, below: &[String]) -> ManifestError {
    ManifestError::NotInFile {
        edit: edit.name(),
        hook: hook.to_string(),
        below: below.iter().any(|known| known == hook),
        known: names(doc),
    }
}

/// The index `position` stands for among `hooks`.
fn index_of(hooks: &ArrayOfTables, edit: &Edit, position: &Position, below: &[String]) -> Result<usize, ManifestError> {
    let named = |name: &String| {
        find(hooks, name).ok_or_else(|| ManifestError::NotInFile {
            edit: edit.name(),
            hook: name.clone(),
            below: below.contains(name),
            known: hooks
                .iter()
                .filter_map(|table| table.get("name").and_then(Item::as_str))
                .map(str::to_string)
                .collect(),
        })
    };
    Ok(match position {
        Position::First => 0,
        Position::Last => hooks.len(),
        Position::Before(name) => named(name)?,
        Position::After(name) => named(name)? + 1,
    })
}

/// Inserts `table` at `at`, keeping the others in order.
fn insert(hooks: &mut ArrayOfTables, at: usize, table: Table) {
    let mut tables: Vec<Table> = Vec::with_capacity(hooks.len() + 1);
    while !hooks.is_empty() {
        tables.push(hooks.remove(0));
    }
    tables.insert(at.min(tables.len()), table);
    for table in tables {
        hooks.push(table);
    }
}

/// The file's entry for `hook`.
fn entry_mut<'d>(
    doc: &'d mut DocumentMut,
    edit: &Edit,
    hook: &str,
    below: &[String],
) -> Result<&'d mut Table, ManifestError> {
    let error = not_in_file(doc, edit, hook, below);
    let hooks = hooks_mut(doc)?;
    let at = find(hooks, hook).ok_or(error)?;
    hooks.get_mut(at).ok_or_else(|| not_in_file_empty(edit, hook))
}

fn not_in_file_empty(edit: &Edit, hook: &str) -> ManifestError {
    ManifestError::NotInFile {
        edit: edit.name(),
        hook: hook.to_string(),
        below: false,
        known: Vec::new(),
    }
}

/// Adds `name` to `[aw] remove`.
fn remove_below(doc: &mut DocumentMut, name: &str) -> Result<(), ManifestError> {
    let aw = doc
        .as_table_mut()
        .entry("aw")
        .or_insert_with(|| Item::Table(Table::new()));
    let aw = aw.as_table_like_mut().ok_or_else(|| ManifestError::Invalid {
        message: "`aw` must be a table".to_string(),
        location: SourceFile::new("aw.toml", "").location(0..0),
    })?;
    let remove = aw
        .entry("remove")
        .or_insert(Item::Value(Value::Array(toml_edit::Array::new())));
    if let Some(list) = remove.as_array_mut()
        && !list.iter().any(|known| known.as_str() == Some(name))
    {
        list.push(name);
    }
    Ok(())
}

/// Sets `key` of `entry` to `table`, in place: a `[hook.<key>]` table keeps
/// its header and comments, an inline one is replaced; an empty `table`
/// removes the key.
fn replace_table(entry: &mut Table, key: &str, table: InlineTable) {
    if table.is_empty() {
        entry.remove(key);
        return;
    }
    if let Some(Item::Table(existing)) = entry.get_mut(key) {
        existing.retain(|name, _| table.contains_key(name));
        for (name, value) in table.iter() {
            let mut value = value.clone();
            value.decor_mut().clear();
            match existing.get_mut(name) {
                // The key keeps its comments.
                Some(Item::Value(old)) => {
                    *value.decor_mut() = old.decor().clone();
                    *old = value;
                }
                _ => {
                    existing.insert(name, Item::Value(value));
                }
            }
        }
        return;
    }
    entry.insert(key, Item::Value(Value::InlineTable(table)));
}

/// How far apart [`lay_out_hooks`] spreads the tables it finds, so the
/// hooks it places fit between them.
const GAP: isize = 1024;

/// Puts the file's `[[hook]]` tables, and the tables under each, in the
/// order of the array, where the first of them was. `toml_edit` writes
/// tables by the position they were read at, so a moved or added table
/// needs one.
fn lay_out_hooks(doc: &mut DocumentMut) {
    spread(doc.as_table_mut());
    let last = last_position(doc.as_table());
    let Some(Item::ArrayOfTables(hooks)) = doc.as_table_mut().get_mut("hook") else {
        return;
    };
    let mut next = hooks.iter().filter_map(Table::position).min().unwrap_or(last + GAP);
    for table in hooks.iter_mut() {
        place(table, &mut next);
    }
}

/// Multiplies the position of every table under `table` by [`GAP`].
fn spread(table: &mut Table) {
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(table) => {
                if let Some(position) = table.position() {
                    table.set_position(position.saturating_mul(GAP));
                }
                spread(table);
            }
            Item::ArrayOfTables(tables) => {
                for table in tables.iter_mut() {
                    if let Some(position) = table.position() {
                        table.set_position(position.saturating_mul(GAP));
                    }
                    spread(table);
                }
            }
            _ => {}
        }
    }
}

fn last_position(table: &Table) -> isize {
    let mut last = table.position().unwrap_or(0);
    for (_, item) in table.iter() {
        match item {
            Item::Table(table) => last = last.max(last_position(table)),
            Item::ArrayOfTables(tables) => {
                for table in tables.iter() {
                    last = last.max(last_position(table));
                }
            }
            _ => {}
        }
    }
    last
}

/// Gives `table` the position `next`, then the tables under it the ones
/// after, in the order they were in.
fn place(table: &mut Table, next: &mut isize) {
    table.set_position(*next);
    *next += 1;
    let mut nested: Vec<(isize, String)> = table
        .iter()
        .filter_map(|(key, item)| match item {
            Item::Table(table) if !table.is_dotted() => Some((table.position().unwrap_or(isize::MAX), key.to_string())),
            Item::ArrayOfTables(_) => Some((isize::MAX, key.to_string())),
            _ => None,
        })
        .collect();
    nested.sort();
    for (_, key) in nested {
        match table.get_mut(&key) {
            Some(Item::Table(inner)) => place(inner, next),
            Some(Item::ArrayOfTables(tables)) => {
                for inner in tables.iter_mut() {
                    place(inner, next);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Manifest;

    const FILE: &str = r#"# My agent.
[aw]
manifest = 1

# Retries the model when it is busy.
[[hook]]
name = "retry"
kind = "model"
path = "retry.wasm"

# The model, talking to Anthropic.
[[hook]]
name = "llm"
kind = "model"
path = "llm.wasm" # built locally
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }

[[hook]]
name = "fs"
kind = "tools"
path = "fs.wasm"

[hook.permissions]
# The project, read-write.
fs = [{ host = "{cwd}", guest = "/work", mode = "rw" }]

# Trailing words.
"#;

    fn apply(edits: &[Edit]) -> Result<String, ManifestError> {
        let file = SourceFile::new("/p/aw.toml", FILE);
        let edited = edit(&file, edits, &["gate".to_string(), "driver".to_string()])?;
        Manifest::parse(SourceFile::new("/p/aw.toml", edited.text.clone())).expect("the result parses");
        Ok(edited.text)
    }

    fn diff(text: &str) -> String {
        crate::manifest::unified_diff(FILE, text, "aw.toml")
    }

    #[test]
    fn adding_a_hook_keeps_comments_and_order() {
        let text = apply(&[Edit::AddHook {
            toml: "# Caches answers.\n[[hook]]\nname = \"cache\"\nkind = \"model\"\npath = \"cache.wasm\"\n".into(),
            position: Some(Position::After("retry".into())),
        }])
        .unwrap();
        insta::assert_snapshot!(diff(&text));
    }

    #[test]
    fn a_hook_without_its_header_goes_last_by_default() {
        let text = apply(&[Edit::AddHook {
            toml: "name = \"shell\"\nkind = \"tools\"\npath = \"shell.wasm\"\n[config]\nshell = \"bash\"\n".into(),
            position: None,
        }])
        .unwrap();
        insta::assert_snapshot!(diff(&text));
    }

    /// `[hook.config]` written without the `[[hook]]` header, as a model
    /// does when told the tool adds the header and `name`, is the new
    /// hook's `config`, not a `hook.config` table inside it.
    #[test]
    fn a_hook_without_its_header_may_still_write_its_tables_under_hook() {
        let text = apply(&[Edit::AddHook {
            toml: "name = \"status\"\nkind = \"tools\"\npath = \"status.wasm\"\n\n[hook.config]\nshell = \"bash\"\n\n[hook.permissions]\nterminal = true\n".into(),
            position: None,
        }])
        .unwrap();
        assert!(!text.contains("hook.hook"), "{text}");
        let manifest = Manifest::parse(SourceFile::new("/p/aw.toml", text.clone())).unwrap();
        let status = manifest.hooks.iter().find(|hook| hook.name == "status").unwrap();
        assert_eq!(
            status.config.table.get("shell").and_then(|v| v.as_str()),
            Some("bash"),
            "{text}"
        );
        assert!(status.permissions.terminal, "{text}");
        insta::assert_snapshot!(diff(&text));

        let twice = apply(&[Edit::AddHook {
            toml: "name = \"status\"\npath = \"status.wasm\"\nconfig = { a = 1 }\n[hook.config]\nb = 2\n".into(),
            position: None,
        }])
        .unwrap_err();
        assert!(twice.to_string().contains("`config` is given twice"), "{twice}");
    }

    #[test]
    fn moving_a_hook_takes_its_tables_and_comments_with_it() {
        let text = apply(&[Edit::MoveHook {
            hook: "fs".into(),
            position: Position::First,
        }])
        .unwrap();
        insta::assert_snapshot!(diff(&text));
    }

    #[test]
    fn config_edits_change_one_key_in_place() {
        let text = apply(&[
            Edit::SetConfig {
                hook: "llm".into(),
                key: "model".into(),
                value: "claude-sonnet-5-5".into(),
            },
            Edit::SetConfig {
                hook: "retry".into(),
                key: "attempts".into(),
                value: "3".into(),
            },
            Edit::UnsetConfig {
                hook: "llm".into(),
                key: "nothing".into(),
            },
        ])
        .unwrap();
        insta::assert_snapshot!(diff(&text));
    }

    #[test]
    fn permissions_limits_and_bindings_are_replaced() {
        let text = apply(&[
            Edit::SetPermissions {
                hook: "fs".into(),
                toml: "fs = [{ host = \"{cwd}\", guest = \"/work\" }]".into(),
            },
            Edit::SetPermissions {
                hook: "llm".into(),
                toml: "{ http = [\"api.anthropic.com:443\", \"example.com:443\"] }".into(),
            },
            Edit::SetLimits {
                hook: "retry".into(),
                toml: "memory_mb = 64".into(),
            },
            Edit::SetBinding {
                hook: "retry".into(),
                toml: "stack = \"cheap\"".into(),
            },
        ])
        .unwrap();
        insta::assert_snapshot!(diff(&text));
    }

    #[test]
    fn removing_a_default_goes_through_aw_remove() {
        let text = apply(&[Edit::RemoveHook("gate".into()), Edit::RemoveHook("retry".into())]).unwrap();
        insta::assert_snapshot!(diff(&text));
    }

    #[test]
    fn edits_name_hooks_the_file_has() {
        let error = apply(&[Edit::SetConfig {
            hook: "gate".into(),
            key: "mode".into(),
            value: "ask".into(),
        }])
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "set-config names hook `gate`, which comes from aw's defaults, not the manifest file"
        );
        let error = apply(&[Edit::MoveHook {
            hook: "llm".into(),
            position: Position::Before("nope".into()),
        }])
        .unwrap_err();
        assert!(
            matches!(&error, ManifestError::NotInFile { hook, known, below: false, .. } if hook == "nope" && known == &["retry", "fs"]),
            "{error:?}"
        );
    }

    #[test]
    fn fragment_errors_point_inside_the_fragment() {
        let error = apply(&[
            Edit::RemoveHook("retry".into()),
            Edit::AddHook {
                toml: "name = \"x\"\npath = \n".into(),
                position: None,
            },
        ])
        .unwrap_err();
        let ManifestError::Syntax { location, .. } = &error else {
            panic!("{error:?}")
        };
        assert_eq!(location.path, PathBuf::from("edit 2 (add-hook)"));
        assert_eq!(location.line, 2);
        let error = apply(&[Edit::SetBinding {
            hook: "llm".into(),
            toml: "config = {}".into(),
        }])
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "`config` is not a binding; set only `stack` and `uses`"
        );
    }

    #[test]
    fn targets_are_every_hook_touched() {
        let file = SourceFile::new("/p/aw.toml", FILE);
        let edited = edit(
            &file,
            &[
                Edit::AddHook {
                    toml: "[[hook]]\nname = \"cache\"\npath = \"c.wasm\"".into(),
                    position: Some(Position::Before("llm".into())),
                },
                Edit::SetConfig {
                    hook: "llm".into(),
                    key: "model".into(),
                    value: "x".into(),
                },
            ],
            &[],
        )
        .unwrap();
        assert_eq!(edited.targets, ["cache", "llm"]);

        // A hook named only as a position is not changed.
        let edited = edit(
            &file,
            &[Edit::AddHook {
                toml: "[[hook]]\nname = \"cache\"\npath = \"c.wasm\"".into(),
                position: Some(Position::After("llm".into())),
            }],
            &[],
        )
        .unwrap();
        assert_eq!(edited.targets, ["cache"]);
    }
}
