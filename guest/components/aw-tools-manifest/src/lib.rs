//! Tools that let the model read and change the agent's own manifest, and
//! the `/manifest` command.
//!
//! ```toml
//! [[hook]]
//! name = "manifest"
//! kind = "tools"
//! source = "aw:tools-manifest@0.2"
//! permissions = { manifest = true }
//! ```
//!
//! Every change goes through the host's `aw:host/manifest`: it is written
//! with the file's comments and order kept, classified, approved by the
//! user at the terminal when it widens what the agent can do, and queued
//! for reload. The host reports when it can take effect. The hook cannot
//! change its own entry, or any entry that holds `manifest`.

use aw::Effect;
use aw::commands::Outcome;
use aw::manifest::{
    self, AppliesAt, Class, Component, ConfigKey, Edit, HookReference, ManifestError, ManifestKey, Position, Summary,
};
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
    /// The rest of the hook's table as TOML, one key per line, without the
    /// `[[hook]]` header and without `name`, which the tool adds: for
    /// example `kind = "model"`, `source = "aw:model-retry@0.2"` and
    /// `config = { attempts = 5 }`. Tables such as `config` and
    /// `permissions` may be inline, as here, or sections after the keys,
    /// `[hook.config]` or `[config]`.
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

fn takes_effect(applies: AppliesAt) -> &'static str {
    match applies {
        AppliesAt::NextStep => "It takes effect when the current driver allows, or next turn.",
        AppliesAt::NextTurn => "It takes effect at the next turn.",
        AppliesAt::Restart => "aw must restart to load it.",
        _ => "The manifest change is pending.",
    }
}

#[aw::hook(permissions(manifest))]
impl Tools for ManifestTools {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        // The keys come from the running aw, so the descriptions name the
        // ones it reads; without them the tools still work.
        let reference = manifest::reference().await.ok();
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
            ToolSpec::without_args(
                "manifest_reference",
                "Lists every other key a `[[hook]]` table takes: `kind`, `source`, `stack`, `uses`, \
                 `permissions`, `limits` and the rest, every grant `permissions` may hold and every \
                 limit, each with what it takes, its default, an example and what it does. Read it \
                 before writing a hook's permissions or limits; a component's own config keys are in \
                 manifest_available.",
            ),
            ToolSpec::new::<AddHook>(
                "manifest_add_hook",
                "Adds a hook to the agent's manifest. Find aw's published components, the line that \
                 names each and the config keys each takes, with manifest_available, and the other keys \
                 of a `[[hook]]` table with manifest_reference. A hook that needs a capability the agent \
                 does not have yet is approved by the user first.",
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
            ToolSpec::new::<Table>("manifest_set_permissions", permissions_description(reference.as_ref())),
            ToolSpec::new::<Table>("manifest_set_limits", limits_description(reference.as_ref())),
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
        // One effect for them all: an edit must not be made twice, and what
        // the others answer changes with every edit.
        tools = tools.into_iter().map(|tool| tool.with_effect(Effect::Once)).collect();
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
            "manifest_reference" => {
                return Ok(match manifest::reference().await {
                    Ok(reference) => ToolResult::ok(&call.id, referenced(&reference)),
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
                    text.push_str(takes_effect(undone.applies));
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
    text.push_str(SEE_REFERENCE);
    text
}

const SEE_REFERENCE: &str = "The keys every `[[hook]]` table takes besides `config`, such as `permissions`, \
                             `limits`, `stack` and `uses`, are listed by manifest_reference.\n";

/// The reference as `manifest_reference` gives it: one block per table,
/// one key each.
fn referenced(reference: &HookReference) -> String {
    let mut text = String::new();
    let mut table = |title: &str, keys: &[ManifestKey]| {
        text.push_str(title);
        text.push('\n');
        for key in keys {
            text.push_str(&format!("  {}\n    {}\n", manifest_key(key), key.example));
        }
    };
    table("A `[[hook]]` table takes these keys:", &reference.hook);
    table(
        "`permissions` (manifest_set_permissions) holds these grants; a hook has nothing it is not granted:",
        &reference.permissions,
    );
    table(
        "`limits` (manifest_set_limits) takes these keys; one left out has its default:",
        &reference.limits,
    );
    text.push_str("The keys each component's `config` takes are listed by manifest_available.\n");
    text
}

/// One key as `manifest_reference` lists it: `name: what it takes;
/// default …. What it does.`
fn manifest_key(key: &ManifestKey) -> String {
    let default = key
        .default
        .as_ref()
        .map(|default| format!("; default {default}"))
        .unwrap_or_default();
    format!("{}: {}{default}. {}", key.key, key.takes, key.doc)
}

fn permissions_description(reference: Option<&HookReference>) -> String {
    let mut text = "Replaces a hook's whole `permissions` in the agent's manifest, as its grants written as \
                    TOML, one per line: a grant left out is removed, so repeat the ones it keeps."
        .to_string();
    if let Some(reference) = reference {
        let examples: Vec<&str> = reference.permissions.iter().map(|key| key.example.as_str()).collect();
        text.push_str(&format!(" The grants, by example: {}.", examples.join("; ")));
    }
    text.push_str(" manifest_reference says what each allows. Granting more is approved by the user first.");
    text
}

fn limits_description(reference: Option<&HookReference>) -> String {
    let mut text = "Replaces a hook's whole `limits` in the agent's manifest, as TOML keys one per line; a \
                    key left out has its default."
        .to_string();
    match reference {
        Some(reference) => {
            text.push_str(" The keys:");
            for key in &reference.limits {
                text.push_str(&format!(" {} For example `{}`.", manifest_key(key), key.example));
            }
        }
        None => text.push_str(" manifest_reference lists the keys."),
    }
    text.push_str(" Raising them is approved by the user first.");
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

fn describe(preview: &Summary) -> String {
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

fn done(call: &ToolCall, applied: &Summary) -> ToolResult {
    let text = if applied.diff.is_empty() {
        "The manifest already says this; nothing changed.".to_string()
    } else {
        format!(
            "Applied a {} change to the manifest.\n{}{}",
            applied.class,
            describe(applied),
            takes_effect(applied.applies)
        )
    };
    ToolResult::ok(&call.id, text).with_status(class(applied.class))
}

fn previewed(call: &ToolCall, preview: &Summary) -> ToolResult {
    let approval = match preview.class {
        _ if matches!(preview.applies, AppliesAt::Restart) => " aw must restart to load it.",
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
    fn applied_edits_say_when_they_can_take_effect() {
        let call = ToolCall::new("call", "manifest_add_hook", "{}");
        for (applies, expected) in [
            (
                AppliesAt::NextStep,
                "It takes effect when the current driver allows, or next turn.",
            ),
            (AppliesAt::NextTurn, "It takes effect at the next turn."),
            (AppliesAt::Restart, "aw must restart to load it."),
        ] {
            let summary = serde_json::from_value(serde_json::json!({
                "class": "neutral", "applies": applies, "diff": "+ hook", "changes": []
            }))
            .unwrap();
            assert_eq!(
                done(&call, &summary).text(),
                format!("Applied a neutral change to the manifest.\n+ hook\n{expected}")
            );
        }
    }

    #[test]
    fn available_components_list_their_config() {
        let components: Vec<Component> = serde_json::from_str(
            r#"[
                {"source": "aw:tools-shell@0.2", "entry": "source = \"aw:tools-shell@0.2\"", "kinds": ["tools"],
                 "description": "Runs commands.", "grants": ["process sh"],
                 "config": [
                    {"key": "program", "doc": "The program to run.", "takes": "a list of strings",
                     "default": null, "required": false, "secret": false},
                    {"key": "shell", "doc": "The shell.", "takes": "a list of strings",
                     "default": "[\"sh\", \"-c\"]", "required": false, "secret": false},
                    {"key": "api_key", "doc": "The key.", "takes": "a string",
                     "default": null, "required": true, "secret": true}]},
                {"source": "aw:tools-manifest@0.2", "entry": "source = \"aw:tools-manifest@0.2\"", "kinds": ["tools"],
                 "description": "", "grants": [], "config": []}
            ]"#,
        )
        .unwrap();
        assert_eq!(
            listed(&components),
            "aw:tools-shell@0.2 (tools)\n  Runs commands.\n  source = \"aw:tools-shell@0.2\"\n  asks for: process sh\n  config:\n    program: a list of strings. The program to run.\n    shell: a list of strings; default [\"sh\", \"-c\"]. The shell.\n    api_key (required, secret, written as { env = \"NAME\" }): a string. The key.\naw:tools-manifest@0.2 (tools)\n  source = \"aw:tools-manifest@0.2\"\n  config: none\n"
                .to_string()
                + SEE_REFERENCE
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
            toml: "[[hook]]\nkind = \"model\"\nsource = \"aw:model-retry@0.2\"".into(),
            position: Some("first".into()),
        })
        .unwrap();
        assert_eq!(
            edits,
            vec![
                Edit::add_hook("name = \"retry\"\nkind = \"model\"\nsource = \"aw:model-retry@0.2\"")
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
            "source": "aw:status-usage@0.2",
            "entry": "source = \"aw:status-usage@0.2\"",
            "kinds": ["output", "commands"],
            "description": "A status line.",
            "grants": ["status 1 line"],
            "config": [],
        }))
        .unwrap();
        assert_eq!(
            listed(&[usage]),
            "aw:status-usage@0.2 (output, commands)\n  A status line.\n  source = \"aw:status-usage@0.2\"\n  \
             asks for: status 1 line\n  config: none\n"
                .to_string()
                + SEE_REFERENCE
        );
        assert!(listed(&[]).contains("no components"));
    }

    #[test]
    fn strings_are_quoted() {
        assert_eq!(toml_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }

    fn reference() -> HookReference {
        serde_json::from_value(serde_json::json!({
            "hook": [
                {"key": "stack", "takes": "a stack name", "default": "\"main\"", "example": "stack = \"cheap\"",
                 "doc": "The stack it joins."},
            ],
            "permissions": [
                {"key": "process", "takes": "a list of programs", "default": null, "example": "process = [\"sh\"]",
                 "doc": "Programs it may start."},
                {"key": "terminal", "takes": "true or false", "default": "false", "example": "terminal = true",
                 "doc": "The terminal."},
            ],
            "limits": [
                {"key": "call_timeout_ms", "takes": "a whole number from 1 to 3600000", "default": "30000",
                 "example": "call_timeout_ms = 300000", "doc": "Milliseconds one call may take."},
            ],
        }))
        .unwrap()
    }

    #[test]
    fn the_reference_lists_each_key_with_an_example() {
        assert_eq!(
            referenced(&reference()),
            "A `[[hook]]` table takes these keys:\n  \
             stack: a stack name; default \"main\". The stack it joins.\n    stack = \"cheap\"\n\
             `permissions` (manifest_set_permissions) holds these grants; a hook has nothing it is not granted:\n  \
             process: a list of programs. Programs it may start.\n    process = [\"sh\"]\n  \
             terminal: true or false; default false. The terminal.\n    terminal = true\n\
             `limits` (manifest_set_limits) takes these keys; one left out has its default:\n  \
             call_timeout_ms: a whole number from 1 to 3600000; default 30000. Milliseconds one call may take.\n    \
             call_timeout_ms = 300000\n\
             The keys each component's `config` takes are listed by manifest_available.\n"
        );
    }

    #[test]
    fn the_limits_and_permissions_tools_name_their_keys() {
        let limits = limits_description(Some(&reference()));
        assert!(
            limits.contains(
                "call_timeout_ms: a whole number from 1 to 3600000; default 30000. Milliseconds one call may take. \
                 For example `call_timeout_ms = 300000`."
            ),
            "{limits}"
        );
        let permissions = permissions_description(Some(&reference()));
        assert!(
            permissions.contains("The grants, by example: process = [\"sh\"]; terminal = true."),
            "{permissions}"
        );
        assert!(permissions.contains("a grant left out is removed"), "{permissions}");
        // Without the reference the tools point at the tool that has it.
        assert!(limits_description(None).contains("manifest_reference lists the keys"));
        assert!(permissions_description(None).contains("manifest_reference says what each allows"));
    }
}
