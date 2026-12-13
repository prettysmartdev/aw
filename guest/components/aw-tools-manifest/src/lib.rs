//! Tools that let the model read and change the agent's own manifest, and
//! the `/manifest` command.
//!
//! ```toml
//! [[hook]]
//! name = "manifest"
//! kind = "tools"
//! source = "aw:tools-manifest@0.1"
//! permissions = { manifest = true }
//! ```
//!
//! Every change goes through the host's `aw:host/manifest`: it is written
//! with the file's comments and order kept, classified, approved by the
//! user at the terminal when it widens what the agent can do, and takes
//! effect at the next turn. The hook cannot change its own entry, or any
//! entry that holds `manifest`.

use aw::commands::Outcome;
use aw::manifest::{self, Class, Component, ConfigKey, Edit, ManifestError, Position, Preview};
use aw::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;

/// The hook takes no config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct ManifestTools {}

#[derive(Deserialize, JsonSchema)]
struct AddHook {
    /// The new hook's name.
    hook: String,
    /// The rest of the hook's `[[hook]]` table, as TOML, without `name`:
    /// for example `kind = "model"` and `source = "aw:model-retry@0.1"` on
    /// their own lines, then `[hook.config]` and its keys.
    toml: String,
    /// Where it goes among the file's hooks: `first`, `last`,
    /// `before <hook>` or `after <hook>`. Last when left out; hooks of one
    /// kind run in this order, middleware first.
    position: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct HookName {
    /// The hook's name.
    hook: String,
}

#[derive(Deserialize, JsonSchema)]
struct SetConfig {
    /// The hook's name.
    hook: String,
    /// The config key.
    key: String,
    /// The new value as TOML, such as `3`, `true`, `"text"` or `["a", "b"]`;
    /// left out, the key is removed. Text that is not TOML is taken as a
    /// string.
    value: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Table {
    /// The hook's name.
    hook: String,
    /// The whole new table, inline (`{ … }`) or as its keys, one per line.
    toml: String,
}

#[derive(Deserialize, JsonSchema)]
struct MoveHook {
    /// The hook's name.
    hook: String,
    /// `first`, `last`, `before <hook>` or `after <hook>`.
    position: String,
}

#[derive(Deserialize, JsonSchema)]
struct Bind {
    /// The hook's name.
    hook: String,
    /// The stack it joins, such as `"cheap"`; `"main"` or empty for the
    /// main stacks.
    stack: Option<String>,
    /// The stacks it calls, by kind, as an inline TOML table such as
    /// `{ model = "cheap" }`; `{}` to call the main stacks.
    uses: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Edits {
    /// The edits, in order. Each is one of the other manifest tools' calls:
    /// `op` names it (`add_hook`, `remove_hook`, `set_config`,
    /// `set_permissions`, `set_limits`, `move_hook` or `bind`) and the rest
    /// are its arguments.
    edits: Vec<Op>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Op {
    /// The edit: `add_hook`, `remove_hook`, `set_config`,
    /// `set_permissions`, `set_limits`, `move_hook` or `bind`.
    op: String,
    /// The hook's name.
    hook: String,
    /// The TOML of `add_hook`, `set_permissions` and `set_limits`.
    toml: Option<String>,
    /// The position of `add_hook` and `move_hook`.
    position: Option<String>,
    /// The config key of `set_config`.
    key: Option<String>,
    /// The config value of `set_config`; left out, the key is removed.
    value: Option<String>,
    /// The stack of `bind`.
    stack: Option<String>,
    /// The uses of `bind`.
    uses: Option<String>,
}

const TAKES_EFFECT: &str = "It takes effect at the next turn.";

#[aw::hook(permissions(manifest))]
impl Tools for ManifestTools {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let mut tools = vec![
            ToolSpec::without_args(
                "manifest_show",
                "Shows the agent's manifest file as written, with aw's default hooks listed below it. \
                 Secrets appear as `{ env = \"NAME\" }` references.",
            ),
            ToolSpec::without_args(
                "manifest_available",
                "Lists aw's published components that manifest_add_hook can add: for each, the line that \
                 names it in a `[[hook]]` table, the hook kinds it provides, what it does, the grants it \
                 asks for, and every key its `config` takes, with its type, default and meaning. A hook's \
                 config may set only those keys, with values of those types; aw refuses anything else.",
            ),
            ToolSpec::new::<AddHook>(
                "manifest_add_hook",
                "Adds a hook to the agent's manifest. Find aw's published components, the line that \
                 names each and the config keys each takes, with manifest_available. A hook that needs a \
                 capability the agent does not have yet is approved by the user first.",
            ),
            ToolSpec::new::<HookName>(
                "manifest_remove_hook",
                "Removes a hook from the agent, its entry or one of aw's default hooks.",
            ),
            ToolSpec::new::<SetConfig>(
                "manifest_set_config",
                "Sets or removes one key of a hook's `config` in the agent's manifest. manifest_available \
                 lists the keys each component takes and their types.",
            ),
            ToolSpec::new::<Table>(
                "manifest_set_permissions",
                "Replaces a hook's `permissions` in the agent's manifest. Granting more is approved by the \
                 user first.",
            ),
            ToolSpec::new::<Table>(
                "manifest_set_limits",
                "Replaces a hook's `limits` in the agent's manifest. Raising them is approved by the user \
                 first.",
            ),
            ToolSpec::new::<MoveHook>(
                "manifest_move_hook",
                "Moves a hook among the agent's hooks; hooks of one kind run in manifest order.",
            ),
            ToolSpec::new::<Bind>(
                "manifest_bind",
                "Sets the stack a hook joins (`stack`) or the stacks it calls (`uses`).",
            ),
            ToolSpec::new::<Edits>(
                "manifest_preview",
                "Shows what a batch of manifest edits would change, and whether the user would have to \
                 approve it, without changing anything.",
            ),
        ];
        tools.extend(next.list().await?);
        Ok(tools)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        let edits = match call.name.as_str() {
            "manifest_show" => {
                return Ok(match manifest::current().await {
                    Ok(text) => ToolResult::ok(&call.id, text),
                    Err(error) => refused(&call, &error),
                });
            }
            "manifest_available" => {
                return Ok(match manifest::available().await {
                    Ok(components) => ToolResult::ok(&call.id, listed(&components)),
                    Err(error) => refused(&call, &error),
                });
            }
            "manifest_preview" => {
                let edits = match call
                    .args::<Edits>()
                    .map_err(|e| e.to_string())
                    .and_then(|args| batch(args.edits))
                {
                    Ok(edits) => edits,
                    Err(error) => return Ok(invalid(&call, &error)),
                };
                return Ok(match manifest::preview(&edits).await {
                    Ok(preview) => previewed(&call, &preview),
                    Err(error) => refused(&call, &error),
                });
            }
            "manifest_add_hook" => args(&call, add_hook),
            "manifest_remove_hook" => args(&call, |args: HookName| Ok(vec![Edit::remove_hook(args.hook)])),
            "manifest_set_config" => args(&call, |args: SetConfig| {
                Ok(vec![match args.value {
                    Some(value) => Edit::set_config(args.hook, args.key, value),
                    None => Edit::unset_config(args.hook, args.key),
                }])
            }),
            "manifest_set_permissions" => args(&call, |args: Table| {
                Ok(vec![Edit::set_permissions(args.hook, args.toml)])
            }),
            "manifest_set_limits" => args(&call, |args: Table| Ok(vec![Edit::set_limits(args.hook, args.toml)])),
            "manifest_move_hook" => args(&call, |args: MoveHook| {
                Ok(vec![Edit::move_hook(args.hook, position(&args.position)?)])
            }),
            "manifest_bind" => args(&call, |args: Bind| Ok(vec![bind(args.hook, args.stack, args.uses)?])),
            _ => return next.call(call).await,
        };
        let edits = match edits {
            Ok(edits) => edits,
            Err(result) => return Ok(*result),
        };
        Ok(match manifest::apply(&edits).await {
            Ok(applied) => done(&call, &applied),
            Err(error) => refused(&call, &error),
        })
    }
}

#[aw::commands]
impl ManifestTools {
    /// Shows the agent's manifest, or undoes the last change a hook made
    /// to it with `/manifest undo`.
    #[command(args = "[undo]")]
    async fn manifest(&self, args: &str) -> aw::Result<Outcome> {
        match args.trim() {
            "" => Ok(Outcome::done(manifest::current().await?)),
            "undo" => Ok(Outcome::done(match manifest::undo().await {
                Ok(undone) => {
                    let mut text = format!("undid the last manifest edit ({} change)", undone.class);
                    if !undone.diff.is_empty() {
                        text.push('\n');
                        text.push_str(undone.diff.trim_end());
                    }
                    text.push('\n');
                    text.push_str(TAKES_EFFECT);
                    text
                }
                Err(ManifestError::Declined) => "undo declined; nothing changed".to_string(),
                Err(error @ ManifestError::Invalid(_)) => return Err(error.into()),
                // aw has shown the user why already.
                Err(_) => return Ok(Outcome::quiet()),
            })),
            other => Err(aw::Error::InvalidInput(format!(
                "`/manifest {other}` is not a manifest command; use `/manifest` or `/manifest undo`"
            ))),
        }
    }
}

/// The call's arguments made into edits, or the result that says why
/// they could not be.
fn args<A, F>(call: &ToolCall, make: F) -> Result<Vec<Edit>, Box<ToolResult>>
where
    A: serde::de::DeserializeOwned,
    F: FnOnce(A) -> Result<Vec<Edit>, String>,
{
    call.args::<A>()
        .map_err(|error| error.to_string())
        .and_then(make)
        .map_err(|error| Box::new(invalid(call, &error)))
}

fn add_hook(args: AddHook) -> Result<Vec<Edit>, String> {
    let body = args.toml.trim_start();
    let body = body.strip_prefix("[[hook]]").unwrap_or(body).trim_start();
    let name = toml_string(&args.hook);
    let edit = Edit::add_hook(format!("name = {name}\n{body}"));
    Ok(vec![match args.position {
        Some(at) => edit.at(position(&at)?),
        None => edit,
    }])
}

fn bind(hook: String, stack: Option<String>, uses: Option<String>) -> Result<Edit, String> {
    let mut toml = String::new();
    if let Some(stack) = stack {
        toml.push_str(&format!("stack = {}\n", toml_string(&stack)));
    }
    if let Some(uses) = uses {
        toml.push_str(&format!("uses = {}\n", uses.trim()));
    }
    if toml.is_empty() {
        return Err("give `stack`, `uses` or both".to_string());
    }
    Ok(Edit::bind(hook, toml))
}

/// `first`, `last`, `before <hook>` or `after <hook>`.
fn position(text: &str) -> Result<Position, String> {
    let text = text.trim();
    let (word, hook) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let hook = hook.trim().trim_matches(['"', '`']).to_string();
    match (word, hook.is_empty()) {
        ("first", true) => Ok(Position::First),
        ("last", true) => Ok(Position::Last),
        ("before", false) => Ok(Position::Before(hook)),
        ("after", false) => Ok(Position::After(hook)),
        _ => Err(format!(
            "position `{text}` is not one of `first`, `last`, `before <hook>` or `after <hook>`"
        )),
    }
}

/// The edits of a `manifest_preview` call.
fn batch(ops: Vec<Op>) -> Result<Vec<Edit>, String> {
    if ops.is_empty() {
        return Err("give at least one edit".to_string());
    }
    let need = |field: Option<String>, name: &str, op: &str| field.ok_or_else(|| format!("`{op}` needs `{name}`"));
    let mut edits = Vec::new();
    for op in ops {
        let kind = op.op.as_str();
        match kind {
            "add_hook" => edits.extend(add_hook(AddHook {
                hook: op.hook,
                toml: need(op.toml, "toml", kind)?,
                position: op.position,
            })?),
            "remove_hook" => edits.push(Edit::remove_hook(op.hook)),
            "set_config" => edits.push(match op.value {
                Some(value) => Edit::set_config(op.hook, need(op.key, "key", kind)?, value),
                None => Edit::unset_config(op.hook, need(op.key, "key", kind)?),
            }),
            "set_permissions" => edits.push(Edit::set_permissions(op.hook, need(op.toml, "toml", kind)?)),
            "set_limits" => edits.push(Edit::set_limits(op.hook, need(op.toml, "toml", kind)?)),
            "move_hook" => edits.push(Edit::move_hook(
                op.hook,
                position(&need(op.position, "position", kind)?)?,
            )),
            "bind" => edits.push(bind(op.hook, op.stack, op.uses)?),
            other => return Err(format!("`{other}` is not an edit")),
        }
    }
    Ok(edits)
}

/// `text` as a TOML basic string.
fn toml_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// The published components, one block each.
fn listed(components: &[Component]) -> String {
    if components.is_empty() {
        return "aw publishes no components in this build.".to_string();
    }
    let mut text = String::new();
    for component in components {
        text.push_str(&format!("{} ({})\n", component.source, component.kinds.join(", ")));
        if !component.description.is_empty() {
            text.push_str(&format!("  {}\n", component.description));
        }
        text.push_str(&format!("  {}\n", component.entry));
        if !component.grants.is_empty() {
            text.push_str(&format!("  asks for: {}\n", component.grants.join(", ")));
        }
        if component.config.is_empty() {
            text.push_str("  config: none\n");
        } else {
            text.push_str("  config:\n");
            for key in &component.config {
                text.push_str(&format!("    {}\n", config_key(key)));
            }
        }
    }
    text
}

/// One config key as `manifest_available` lists it: `name (required):
/// what it takes; default …. What it does.`
fn config_key(key: &ConfigKey) -> String {
    let mut marks = Vec::new();
    if key.required {
        marks.push("required".to_string());
    }
    if key.secret {
        marks.push("secret, written as { env = \"NAME\" }".to_string());
    }
    let marks = if marks.is_empty() {
        String::new()
    } else {
        format!(" ({})", marks.join(", "))
    };
    let default = key
        .default
        .as_ref()
        .map(|default| format!("; default {default}"))
        .unwrap_or_default();
    format!("{}{marks}: {}{default}. {}", key.key, key.takes, key.doc)
}

fn describe(preview: &Preview) -> String {
    let mut text = String::new();
    for change in &preview.changes {
        text.push_str(&format!("- {change}\n"));
    }
    if !preview.diff.is_empty() {
        text.push_str(preview.diff.trim_end());
        text.push('\n');
    }
    text
}

fn class(class: Class) -> String {
    class.to_string()
}

fn done(call: &ToolCall, applied: &Preview) -> ToolResult {
    let text = if applied.diff.is_empty() {
        "The manifest already says this; nothing changed.".to_string()
    } else {
        format!(
            "Applied a {} change to the manifest.\n{}{TAKES_EFFECT}",
            applied.class,
            describe(applied)
        )
    };
    ToolResult::ok(&call.id, text).with_status(class(applied.class))
}

fn previewed(call: &ToolCall, preview: &Preview) -> ToolResult {
    let approval = match preview.class {
        Class::Widening => " The user would be asked to approve it.",
        _ => "",
    };
    ToolResult::ok(
        &call.id,
        format!(
            "Nothing changed. These edits are a {} change.{approval}\n{}",
            preview.class,
            describe(preview)
        ),
    )
    .with_status(class(preview.class))
}

fn refused(call: &ToolCall, error: &ManifestError) -> ToolResult {
    let (status, text) = match error {
        ManifestError::Denied(message) => ("denied", format!("Refused: {message}")),
        ManifestError::Invalid(message) => ("invalid", format!("The edits do not apply: {message}")),
        ManifestError::Conflict(message) => (
            "conflict",
            format!("Nothing changed: {message}. Read the manifest again with manifest_show and retry."),
        ),
        ManifestError::NeedsApproval(message) => (
            "needs approval",
            format!(
                "Nothing changed: {message}. Nobody is at the terminal to approve it; tell the user what to \
                 change in the manifest file instead."
            ),
        ),
        ManifestError::Declined => (
            "declined",
            "The user declined the change; nothing changed. Do not ask again unless the user does.".to_string(),
        ),
        ManifestError::Failed(message) => ("failed", format!("Nothing changed: {message}")),
        _ => ("failed", format!("Nothing changed: {error}")),
    };
    ToolResult::error(&call.id, text).with_status(status)
}

fn invalid(call: &ToolCall, error: &str) -> ToolResult {
    ToolResult::error(&call.id, format!("invalid arguments for {}: {error}", call.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_components_list_their_config() {
        let components: Vec<Component> = serde_json::from_str(
            r#"[
                {"source": "aw:tools-shell@0.1", "entry": "source = \"aw:tools-shell@0.1\"", "kinds": ["tools"],
                 "description": "Runs commands.", "grants": ["process sh"],
                 "config": [
                    {"key": "program", "doc": "The program to run.", "takes": "a list of strings",
                     "default": null, "required": false, "secret": false},
                    {"key": "shell", "doc": "The shell.", "takes": "a list of strings",
                     "default": "[\"sh\", \"-c\"]", "required": false, "secret": false},
                    {"key": "api_key", "doc": "The key.", "takes": "a string",
                     "default": null, "required": true, "secret": true}]},
                {"source": "aw:tools-manifest@0.1", "entry": "source = \"aw:tools-manifest@0.1\"", "kinds": ["tools"],
                 "description": "", "grants": [], "config": []}
            ]"#,
        )
        .unwrap();
        assert_eq!(
            listed(&components),
            "aw:tools-shell@0.1 (tools)\n  Runs commands.\n  source = \"aw:tools-shell@0.1\"\n  asks for: process sh\n  config:\n    program: a list of strings. The program to run.\n    shell: a list of strings; default [\"sh\", \"-c\"]. The shell.\n    api_key (required, secret, written as { env = \"NAME\" }): a string. The key.\naw:tools-manifest@0.1 (tools)\n  source = \"aw:tools-manifest@0.1\"\n  config: none\n"
        );
    }

    #[test]
    fn positions_parse() {
        assert_eq!(position("first"), Ok(Position::First));
        assert_eq!(position(" last "), Ok(Position::Last));
        assert_eq!(position("before llm"), Ok(Position::Before("llm".into())));
        assert_eq!(position("after `fs`"), Ok(Position::After("fs".into())));
        assert!(position("before").unwrap_err().contains("`before <hook>`"));
        assert!(position("middle").is_err());
    }

    #[test]
    fn added_hooks_are_named() {
        let edits = add_hook(AddHook {
            hook: "retry".into(),
            toml: "[[hook]]\nkind = \"model\"\nsource = \"aw:model-retry@0.1\"".into(),
            position: Some("first".into()),
        })
        .unwrap();
        assert_eq!(
            edits,
            vec![
                Edit::add_hook("name = \"retry\"\nkind = \"model\"\nsource = \"aw:model-retry@0.1\"")
                    .at(Position::First)
            ]
        );
    }

    #[test]
    fn bindings_need_a_value() {
        assert_eq!(
            bind("llm".into(), Some("cheap".into()), None),
            Ok(Edit::bind("llm", "stack = \"cheap\"\n"))
        );
        assert!(bind("llm".into(), None, None).is_err());
    }

    fn op(op: &str, hook: &str) -> Op {
        Op {
            op: op.into(),
            hook: hook.into(),
            toml: None,
            position: None,
            key: None,
            value: None,
            stack: None,
            uses: None,
        }
    }

    #[test]
    fn batches_read_every_edit() {
        let set = Op {
            key: Some("model".into()),
            value: Some("x".into()),
            ..op("set_config", "llm")
        };
        let moved = Op {
            position: Some("first".into()),
            ..op("move_hook", "fs")
        };
        assert_eq!(
            batch(vec![set, moved]).unwrap(),
            vec![
                Edit::set_config("llm", "model", "x"),
                Edit::move_hook("fs", Position::First)
            ]
        );
        assert!(batch(Vec::new()).unwrap_err().contains("at least one"));
        assert!(batch(vec![op("drop", "x")]).unwrap_err().contains("not an edit"));
        assert!(batch(vec![op("set_limits", "x")]).unwrap_err().contains("needs `toml`"));
    }

    #[test]
    fn components_are_listed_one_block_each() {
        let usage: Component = serde_json::from_value(serde_json::json!({
            "source": "aw:status-usage@0.1",
            "entry": "source = \"aw:status-usage@0.1\"",
            "kinds": ["output", "commands"],
            "description": "A status line.",
            "grants": ["status 1 line"],
            "config": [],
        }))
        .unwrap();
        assert_eq!(
            listed(&[usage]),
            "aw:status-usage@0.1 (output, commands)\n  A status line.\n  source = \"aw:status-usage@0.1\"\n  \
             asks for: status 1 line\n  config: none\n"
        );
        assert!(listed(&[]).contains("no components"));
    }

    #[test]
    fn strings_are_quoted() {
        assert_eq!(toml_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }
}
