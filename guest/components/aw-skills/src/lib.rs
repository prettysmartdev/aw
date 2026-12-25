//! Agent Skills: lists the skills in the granted directories for the
//! model, activates them when the model calls `skill_activate` or the user
//! types `/<skill>`, reads the files inside them, and optionally lets an
//! active skill's `allowed-tools` skip the gates below.
//!
//! ```toml
//! [[hook]]
//! name = "skills"
//! source = "aw:skills@0.2"
//! permissions = { fs = [{ host = "{cwd}", mode = "ro" }, { host = "{home}/.agents/skills", mode = "ro" }] }
//! ```
//!
//! One instance serves four exports. As `context` middleware it adds the
//! catalogue of skills (name, description, location) and the instructions
//! of every active skill to the system prompt, so active skills survive
//! compaction and never appear twice. As `tools` it offers `skill_activate`
//! and `skill_read`. Its commands are `/<skill> [request]` for each skill
//! and `/skills`. As a `gate` it defers to the gates below unless
//! `allowed_tools = true`.
//!
//! With `allowed_tools = true`, `allowed-tools` is honoured only for a skill
//! in one of `trusted_dirs`: absolute directories outside the project,
//! which no repository and no tool of the model writes. The hook cannot
//! tell which granted directory is the project, so the user names the
//! others. Activating such a skill asks the user, showing what it would
//! allow; the rules approved then are kept in the hook's state and are the
//! only ones the gate uses, so a later edit of the `SKILL.md` changes
//! nothing until the skill is activated, and approved, again. A bare `Bash`
//! is never a rule. Skills in `trusted_dirs` also win a name clash.
//!
//! The hook reads only the directories it is granted, and never runs a
//! program: a skill's scripts run through whatever shell tool the manifest
//! grants.

mod allowed;
mod catalog;
mod discover;
mod frontmatter;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use aw::commands::{CommandSpec, Outcome};
use aw::prelude::*;
use aw::{Effect, State};
use serde::Deserialize;

use crate::discover::{Found, Scanner};

/// The skills the model or the user activated this session.
const ACTIVE: State<BTreeSet<String>> = State::new("active");

/// The `allowed-tools` tokens the user approved for each skill when it was
/// activated: the only rules the gate uses, whatever the skill's file says
/// later.
const ALLOWED: State<BTreeMap<String, Vec<String>>> = State::new("allowed");

/// The tokens approved at the gate for an activation that is about to run.
const PENDING: State<BTreeMap<String, Vec<String>>> = State::new("pending");

/// The most files listed for one active skill.
const MAX_RESOURCES: usize = 50;

/// The most bytes `skill_read` returns.
const MAX_READ: usize = 100 * 1024;

/// The hook's config.
#[derive(Deserialize, aw::Settings, aw::Config)]
#[serde(deny_unknown_fields)]
struct Skills {
    /// Where to look for skill directories, as a JSON list: each relative
    /// to every granted directory, or absolute.
    #[setting(json)]
    #[serde(default = "default_dirs")]
    #[config(default = [".agents/skills", "skills"])]
    dirs: Vec<String>,
    /// Lets an active skill's `allowed-tools` skip the gates below, for skills in `trusted_dirs` only, as approved when the skill is activated.
    #[setting(default = false)]
    #[serde(default)]
    allowed_tools: bool,
    /// Skill directories outside the project, as absolute paths, such as `/home/me/.agents/skills`: their skills win a name clash, and only their `allowed-tools` are honoured. Never name a directory a repository or a tool of the model can write.
    #[serde(default)]
    trusted_dirs: Vec<String>,
    /// The names `allowed-tools` uses, mapped to aw's tool names, over
    /// the defaults (`Read`, `Write`, `Edit`, `Bash`).
    #[serde(default)]
    tools: BTreeMap<String, String>,
    /// Puts the catalogue of skills in the system prompt; with `false`, it
    /// is only in `skill_activate`'s description.
    #[setting(default = true)]
    #[serde(default = "yes")]
    #[config(default = true)]
    catalog: bool,
    /// The most bytes of an active skill's instructions sent to the model.
    #[serde(default = "default_max_body")]
    #[config(default = 65536)]
    max_body_bytes: usize,
    #[serde(skip)]
    scanner: RefCell<Scanner>,
    #[serde(skip)]
    logged: RefCell<BTreeSet<String>>,
}

#[test]
fn config_declaration_matches_contract() {
    assert_eq!(
        aw::__private::config_json::<Skills>(),
        include_str!("config.expected.json").trim_end()
    );
}

fn default_dirs() -> Vec<String> {
    vec![".agents/skills".to_string(), "skills".to_string()]
}

fn yes() -> bool {
    true
}

fn default_max_body() -> usize {
    64 * 1024
}

#[derive(Deserialize)]
struct Activate {
    name: String,
}

#[derive(Deserialize)]
struct Read {
    name: String,
    path: String,
}

impl Skills {
    /// The skills now, scanning again what changed. Problems are logged
    /// once each.
    fn skills(&self) -> Found {
        let roots = discover::roots(&aw::fs::granted_dirs(), &self.dirs, &self.trusted_dirs);
        let (found, _) = self.scanner.borrow_mut().scan(&roots);
        let mut logged = self.logged.borrow_mut();
        for problem in &found.problems {
            let line = format!("{}: {}", problem.path.display(), problem.message);
            if logged.insert(line.clone()) {
                if problem.skipped {
                    aw::log!(warn, { "path": problem.path.to_string_lossy() }, "skill skipped: {line}");
                } else {
                    aw::log!(warn, { "path": problem.path.to_string_lossy() }, "skill: {line}");
                }
            }
        }
        found
    }

    fn active() -> BTreeSet<String> {
        ACTIVE.get().ok().flatten().unwrap_or_default()
    }

    fn activate(name: &str) -> aw::Result<bool> {
        let mut added = false;
        ACTIVE.update(|active| added = active.insert(name.to_string()))?;
        Ok(added)
    }

    /// The `allowed-tools` mapping: the defaults with the config's entries
    /// over them.
    fn tool_names(&self) -> BTreeMap<String, String> {
        let mut tools = allowed::default_tools();
        tools.extend(self.tools.clone());
        tools
    }

    /// The `allowed-tools` tokens of `skill` the gate would honour: those
    /// that make a rule, when `allowed_tools` is on and the skill is in one
    /// of `trusted_dirs`; none otherwise.
    fn offered(&self, skill: &discover::Skill) -> Vec<String> {
        offered(
            self.allowed_tools,
            discover::is_trusted(&skill.dir, &self.trusted_dirs),
            &skill.front.allowed_tools,
            &self.tool_names(),
        )
    }

    /// Whether activating `name` needs the user's word on `tokens`: there
    /// are some, and they are not what was approved already.
    fn needs_approval(name: &str, tokens: &[String]) -> aw::Result<bool> {
        Ok(!tokens.is_empty()
            && ALLOWED.get()?.and_then(|allowed| allowed.get(name).cloned()).as_deref() != Some(tokens))
    }

    /// Forgets what was approved for `name`, or for every skill.
    fn forget(name: Option<&str>) -> aw::Result<()> {
        match name {
            Some(name) => {
                ALLOWED.update(|allowed| {
                    allowed.remove(name);
                })?;
                PENDING.update(|pending| {
                    pending.remove(name);
                })
            }
            None => {
                ALLOWED.delete()?;
                PENDING.delete()
            }
        }
    }

    /// The gate's answer to a `skill_activate` call: asks the user when the
    /// skill would pre-approve calls, showing which, and keeps exactly what
    /// they approved for the activation.
    async fn check_activation(&self, request: CheckRequest, next: &Next<Self>) -> aw::Result<Decision> {
        let Ok(args) = request.call.args::<Activate>() else {
            return next.check(request).await;
        };
        let found = self.skills();
        let Some(skill) = found.get(&args.name) else {
            return next.check(request).await;
        };
        let name = skill.front.name.clone();
        let tokens = self.offered(skill);
        if !Self::needs_approval(&name, &tokens)? {
            return next.check(request).await;
        }
        let question = activation_question(&name, &tokens, &self.tool_names(), request.origin.as_deref());
        match aw::prompt::ask(question).await?.as_str() {
            "y" => {
                PENDING.update(|pending| {
                    pending.insert(name, tokens);
                })?;
                Ok(Decision::Allow(request.call))
            }
            "k" => {
                Self::forget(Some(&name))?;
                Ok(Decision::Allow(request.call))
            }
            _ => Ok(Decision::Deny("the user declined to activate the skill".to_string())),
        }
    }

    fn activate_spec(&self, found: &Found) -> ToolSpec {
        let names: Vec<&str> = found.skills.iter().map(|skill| skill.front.name.as_str()).collect();
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "enum": names, "description": "The skill to activate." }
            },
            "required": ["name"]
        });
        let mut description = "Loads a skill's full instructions, which then stay in the system prompt for the \
                               rest of the session. Call it when the task matches a skill's description."
            .to_string();
        if !self.catalog {
            description.push_str("\n\n");
            description.push_str(&catalog::catalog(&found.skills));
        }
        ToolSpec::with_schema("skill_activate", description, schema.to_string()).with_effect(Effect::Once)
    }

    fn read_spec(found: &Found) -> ToolSpec {
        let names: Vec<&str> = found.skills.iter().map(|skill| skill.front.name.as_str()).collect();
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "enum": names, "description": "The skill the file belongs to." },
                "path": { "type": "string", "description": "The file, relative to the skill's directory, such as `references/forms.md`." }
            },
            "required": ["name", "path"]
        });
        ToolSpec::with_schema(
            "skill_read",
            "Reads a text file inside a skill's directory, such as a reference or a script it mentions.",
            schema.to_string(),
        )
        .with_effect(Effect::Pure)
    }

    fn call_activate(&self, call: &ToolCall) -> ToolResult {
        let args: Activate = match call.args() {
            Ok(args) => args,
            Err(error) => return ToolResult::error(&call.id, error.to_string()),
        };
        let found = self.skills();
        let Some(skill) = found.get(&args.name) else {
            return ToolResult::error(&call.id, unknown(&args.name, &found));
        };
        let activated = Self::activate(&skill.front.name).and_then(|added| {
            // What the user approved at the gate for this activation, and
            // nothing the file may say by now.
            let mut approved = None;
            PENDING.update(|pending| approved = pending.remove(&skill.front.name))?;
            if let Some(tokens) = approved {
                ALLOWED.update(|allowed| {
                    allowed.insert(skill.front.name.clone(), tokens);
                })?;
            }
            Ok(added)
        });
        match activated {
            Ok(added) => {
                let (files, cut) = discover::resources(&skill.dir, MAX_RESOURCES);
                let first = if added {
                    format!(
                        "Activated the skill `{}`. Its instructions are in the system prompt from your next step on.",
                        skill.front.name
                    )
                } else {
                    format!(
                        "The skill `{}` is already active: its instructions are in the system prompt.",
                        skill.front.name
                    )
                };
                ToolResult::ok(
                    &call.id,
                    format!(
                        "{first}\nSkill directory: {}\n{}",
                        skill.dir.display(),
                        catalog::resources(&files, cut)
                    )
                    .trim_end()
                    .to_string(),
                )
                .with_status(skill.front.name.clone())
            }
            Err(error) => ToolResult::error(&call.id, format!("could not activate the skill: {error}")),
        }
    }

    fn call_read(&self, call: &ToolCall) -> ToolResult {
        let args: Read = match call.args() {
            Ok(args) => args,
            Err(error) => return ToolResult::error(&call.id, error.to_string()),
        };
        let found = self.skills();
        let Some(skill) = found.get(&args.name) else {
            return ToolResult::error(&call.id, unknown(&args.name, &found));
        };
        let path = match discover::inside(&skill.dir, &args.path) {
            Ok(path) => path,
            Err(error) => return ToolResult::error(&call.id, error),
        };
        match read_text(&path) {
            Ok(text) => ToolResult::ok(&call.id, text),
            Err(error) => ToolResult::error(&call.id, error),
        }
    }

    /// The commands: `/skills`, and one per skill whose name the session
    /// can take as a command.
    fn command_specs(found: &Found) -> Vec<CommandSpec> {
        let mut specs = vec![
            CommandSpec::new(
                "skills",
                "Lists the skills, which are active and any problems; `/skills off [name]` deactivates",
            )
            .args_hint("[off [name]]"),
        ];
        for skill in &found.skills {
            if is_command(&skill.front.name) {
                specs.push(
                    CommandSpec::new(skill.front.name.clone(), first_line(&skill.front.description))
                        .args_hint("[request]"),
                );
            }
        }
        specs
    }

    /// `/skills`: the list, or deactivation.
    fn skills_command(&self, args: &str) -> aw::Result<Outcome> {
        let mut words = args.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (None, _, _) => Ok(Outcome::done(self.report())),
            (Some("off"), None, _) => {
                ACTIVE.set(&BTreeSet::new())?;
                Self::forget(None)?;
                Ok(Outcome::done("no skill is active now"))
            }
            (Some("off"), Some(name), None) => {
                let mut removed = false;
                ACTIVE.update(|active| removed = active.remove(name))?;
                Self::forget(Some(name))?;
                if removed {
                    Ok(Outcome::done(format!("the skill {name} is no longer active")))
                } else {
                    Ok(Outcome::done(format!("the skill {name} was not active")))
                }
            }
            _ => Err(aw::Error::InvalidInput(
                "use /skills, /skills off or /skills off <name>".to_string(),
            )),
        }
    }

    /// What `/skills` shows.
    fn report(&self) -> String {
        let found = self.skills();
        let active = Self::active();
        let mut text = String::new();
        if found.skills.is_empty() {
            let roots = discover::roots(&aw::fs::granted_dirs(), &self.dirs, &self.trusted_dirs);
            if roots.is_empty() {
                text.push_str("no skills: the hook is granted no directory; grant one read-only, as\npermissions = { fs = [{ host = \"{cwd}\", mode = \"ro\" }] }\n");
            } else {
                text.push_str("no skills found in:\n");
                for root in roots {
                    text.push_str(&format!("  {}\n", root.display()));
                }
            }
        } else {
            text.push_str("skills:\n");
            for skill in &found.skills {
                let mark = if active.contains(&skill.front.name) { "●" } else { " " };
                let command = if is_command(&skill.front.name) {
                    String::new()
                } else {
                    " (no command: its name cannot be one)".to_string()
                };
                text.push_str(&format!(
                    "{mark} {}  {}{command}\n",
                    skill.front.name,
                    first_line(&skill.front.description)
                ));
            }
        }
        if self.allowed_tools {
            let tools = self.tool_names();
            let approved = ALLOWED.get().ok().flatten().unwrap_or_default();
            for skill in &found.skills {
                let name = &skill.front.name;
                if skill.front.allowed_tools.is_empty() {
                    continue;
                }
                if !discover::is_trusted(&skill.dir, &self.trusted_dirs) {
                    text.push_str(&format!(
                        "{name}: allowed-tools ignored, the skill is not in one of the hook's `trusted_dirs`\n"
                    ));
                    continue;
                }
                let (_, ignored) = allowed::rules(&skill.front.allowed_tools, &tools);
                if !ignored.is_empty() {
                    text.push_str(&format!(
                        "{name}: allowed-tools ignored, no aw tool or every shell command: {}\n",
                        aw::display::escape(&ignored.join(" "))
                    ));
                }
                if let Some(tokens) = approved.get(name).filter(|_| active.contains(name)) {
                    let (rules, _) = allowed::rules(tokens, &tools);
                    let rules: Vec<String> = rules.iter().map(allowed::Rule::describe).collect();
                    text.push_str(&format!("{name}: allows without asking: {}\n", rules.join("; ")));
                }
            }
        }
        for problem in &found.problems {
            let what = if problem.skipped { "skipped" } else { "warning" };
            text.push_str(&format!("{what}: {}: {}\n", problem.path.display(), problem.message));
        }
        text.trim_end().to_string()
    }

    /// The active skills that still exist, with their instructions.
    fn active_blocks(&self, found: &Found) -> Vec<String> {
        let active = Self::active();
        found
            .skills
            .iter()
            .filter(|skill| active.contains(&skill.front.name))
            .filter_map(|skill| match discover::body(skill) {
                Ok(body) => {
                    let (files, cut) = discover::resources(&skill.dir, MAX_RESOURCES);
                    Some(catalog::content(
                        &skill.front.name,
                        &skill.dir,
                        &body,
                        self.max_body_bytes,
                        &files,
                        cut,
                    ))
                }
                Err(error) => {
                    aw::log!(warn, "skill {}: {error}", skill.front.name);
                    None
                }
            })
            .collect()
    }
}

#[aw::hook(permissions(fs = [{ mode = "ro" }]))]
impl Context for Skills {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        let found = self.skills();
        if self.catalog && !found.skills.is_empty() {
            req.system.push(catalog::catalog(&found.skills));
        }
        req.system.extend(self.active_blocks(&found));
        Ok(req)
    }
}

#[aw::hook]
impl Tools for Skills {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let mut tools = next.list().await?;
        let found = self.skills();
        if !found.skills.is_empty() {
            tools.push(self.activate_spec(&found));
            tools.push(Self::read_spec(&found));
        }
        Ok(tools)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        match call.name.as_str() {
            "skill_activate" => Ok(self.call_activate(&call)),
            "skill_read" => Ok(self.call_read(&call)),
            _ => next.call(call).await,
        }
    }
}

#[aw::hook]
impl Gate for Skills {
    async fn check(&self, request: CheckRequest, next: &Next<Self>) -> aw::Result<Decision> {
        if !self.allowed_tools {
            return next.check(request).await;
        }
        if request.call.name == "skill_activate" {
            return self.check_activation(request, next).await;
        }
        let active = Self::active();
        let approved = ALLOWED.get()?.unwrap_or_default();
        if active.is_empty() || approved.is_empty() {
            return next.check(request).await;
        }
        let found = self.skills();
        // A skill that left `trusted_dirs`, or is gone, allows nothing more.
        let usable = |name: &str| {
            found
                .get(name)
                .is_some_and(|skill| discover::is_trusted(&skill.dir, &self.trusted_dirs))
        };
        let allowed = pre_approved(&approved, &active, usable, &self.tool_names(), &request.call);
        if allowed {
            Ok(Decision::Allow(request.call))
        } else {
            next.check(request).await
        }
    }
}

impl aw::Commands for Skills {
    async fn list(&self) -> aw::Result<Vec<CommandSpec>> {
        Ok(Self::command_specs(&self.skills()))
    }

    async fn invoke(&self, name: &str, args: &str) -> aw::Result<Outcome> {
        if name == "skills" {
            return self.skills_command(args);
        }
        let found = self.skills();
        let Some(skill) = found.get(name) else {
            return Err(aw::Error::InvalidInput(unknown(name, &found)));
        };
        let name = skill.front.name.clone();
        let tokens = self.offered(skill);
        if Self::needs_approval(&name, &tokens)? {
            // The user typed the command, and still sees what the skill
            // would allow before it does.
            let question = activation_question(&name, &tokens, &self.tool_names(), None);
            match aw::prompt::ask(question).await.as_deref() {
                Ok("y") => ALLOWED.update(|allowed| {
                    allowed.insert(name.clone(), tokens);
                })?,
                Ok("k") => Self::forget(Some(&name))?,
                Ok(_) => return Ok(Outcome::done(format!("the skill {name} was not activated"))),
                // Nobody to ask: the skill is active and allows nothing.
                Err(error) => {
                    aw::log!(warn, "skill {name}: its allowed-tools were not approved: {error}");
                    Self::forget(Some(&name))?;
                }
            }
        }
        Self::activate(&name)?;
        let message = if args.is_empty() {
            format!("Use the {} skill.", skill.front.name)
        } else {
            args.to_string()
        };
        Ok(Outcome::submit(message))
    }
}

aw::export_commands!(Skills);

/// The `allowed-tools` tokens a skill may have honoured: those of `tokens`
/// that make a rule, when the gate is `enabled` and the skill is `trusted`.
fn offered(enabled: bool, trusted: bool, tokens: &[String], tools: &BTreeMap<String, String>) -> Vec<String> {
    if !enabled || !trusted {
        return Vec::new();
    }
    tokens
        .iter()
        .filter(|token| !allowed::rules(std::slice::from_ref(token), tools).0.is_empty())
        .cloned()
        .collect()
}

/// The question asked before a skill that pre-approves calls is activated:
/// every rule, in words, so the user approves the rules and not a name.
fn activation_question(
    name: &str,
    tokens: &[String],
    tools: &BTreeMap<String, String>,
    origin: Option<&str>,
) -> Question {
    let (rules, _) = allowed::rules(tokens, tools);
    let mut text = format!(
        "Activate the skill {}? It asks to run these without asking, for the rest of the session:",
        aw::display::escape(name)
    );
    for rule in &rules {
        text.push_str("\n    ");
        text.push_str(&rule.describe());
    }
    text.push('\n');
    let mut question = Question::new(text)
        .choice("y", "yes, and allow these")
        .choice("k", "activate, keep asking")
        .choice("n", "no")
        .default_choice("n");
    if let Some(origin) = origin {
        question = question.source(origin);
    }
    question
}

/// Whether the rules approved for an active, still usable skill allow
/// `call`. Only `approved` counts: what was shown and accepted when each
/// skill was activated.
fn pre_approved(
    approved: &BTreeMap<String, Vec<String>>,
    active: &BTreeSet<String>,
    usable: impl Fn(&str) -> bool,
    tools: &BTreeMap<String, String>,
    call: &ToolCall,
) -> bool {
    approved
        .iter()
        .filter(|(name, _)| active.contains(*name) && usable(name))
        .any(|(_, tokens)| {
            let (rules, _) = allowed::rules(tokens, tools);
            allowed::allows(&rules, &call.name, &call.arguments)
        })
}

/// Whether the session can offer `name` as a command: lowercase letters,
/// digits, `-` and `_`, starting with a letter, and not `skills`.
fn is_command(name: &str) -> bool {
    name != "skills"
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The first line of `text`, at most 80 characters.
fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > 80 {
        format!("{}…", line.chars().take(79).collect::<String>())
    } else {
        line.to_string()
    }
}

fn unknown(name: &str, found: &Found) -> String {
    let names: Vec<&str> = found.skills.iter().map(|skill| skill.front.name.as_str()).collect();
    if names.is_empty() {
        format!("there is no skill `{name}`: no skills were found")
    } else {
        format!("there is no skill `{name}`; the skills are: {}", names.join(", "))
    }
}

/// The text of the file at `path`, cut at [`MAX_READ`] bytes.
fn read_text(path: &PathBuf) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("could not read {}: it does not exist", path.display()),
        _ => format!("could not read {}: {error}", path.display()),
    })?;
    let cut = bytes.len() > MAX_READ;
    let shown = if cut { &bytes[..MAX_READ] } else { &bytes[..] };
    let text = match std::str::from_utf8(shown) {
        Ok(text) => text.to_string(),
        Err(error) if cut && error.error_len().is_none() => {
            String::from_utf8_lossy(&shown[..error.valid_up_to()]).into_owned()
        }
        Err(_) => {
            return Err(format!(
                "{} is not a text file; use a tool that handles binary files",
                path.display()
            ));
        }
    };
    if cut {
        Ok(format!("{text}\n[cut at {MAX_READ} bytes of {}]", bytes.len()))
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_follow_the_registry() {
        assert!(is_command("pdf-tools"));
        assert!(!is_command("3d"));
        assert!(!is_command("skills"));
        assert!(!is_command("PDF"));
    }

    fn tokens(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(|token| token.to_string()).collect()
    }

    #[test]
    fn allowed_tools_are_offered_only_by_trusted_skills_with_the_gate_on() {
        let tools = allowed::default_tools();
        let all = tokens(&["Bash", "Bash(git:*)", "Read", "WebFetch"]);
        assert_eq!(offered(true, true, &all, &tools), ["Bash(git:*)", "Read"]);
        // A project's skill, or the gate off: nothing, whatever it asks for.
        assert!(offered(true, false, &all, &tools).is_empty());
        assert!(offered(false, true, &all, &tools).is_empty());
        // A bare shell tool alone offers nothing.
        assert!(offered(true, true, &tokens(&["Bash"]), &tools).is_empty());
    }

    #[test]
    fn the_activation_question_shows_every_rule() {
        let tools = allowed::default_tools();
        let question = activation_question(
            "pdf\u{1b}[2J",
            &tokens(&["Bash(git:*)", "Read", "Bash(npm test)"]),
            &tools,
            Some("driver-2"),
        );
        assert_eq!(
            question.text,
            "Activate the skill pdf\\e[2J? It asks to run these without asking, for the rest of the session:\n    \
             every shell command that starts with `git`, whatever its arguments make git do\n    \
             every read_file call\n    \
             the shell command `npm test`\n"
        );
        assert_eq!(question.default_key.as_deref(), Some("n"));
        assert_eq!(question.source.as_deref(), Some("driver-2"));
        let keys: Vec<&str> = question.choices.iter().map(|choice| choice.key.as_str()).collect();
        assert_eq!(keys, ["y", "k", "n"]);
    }

    #[test]
    fn only_rules_approved_at_activation_allow_a_call() {
        let tools = allowed::default_tools();
        let approved = BTreeMap::from([
            ("git-helper".to_string(), tokens(&["Bash(git:*)"])),
            ("stale".to_string(), tokens(&["Write"])),
            ("moved".to_string(), tokens(&["Edit"])),
        ]);
        let active = BTreeSet::from(["git-helper".to_string(), "moved".to_string(), "new".to_string()]);
        let usable = |name: &str| name != "moved";
        let allows = |name: &str, arguments: &str| {
            pre_approved(&approved, &active, usable, &tools, &ToolCall::new("1", name, arguments))
        };
        assert!(allows("shell", r#"{"command":"git status"}"#));
        assert!(!allows("shell", r#"{"command":"git status; rm -rf /"}"#));
        assert!(!allows("shell", r#"{"command":"rm -rf /"}"#));
        // Approved once, no longer active: nothing.
        assert!(!allows("write_file", "{}"));
        // Active, but it left the trusted directories: nothing.
        assert!(!allows("edit_file", "{}"));
        // Active without an approval, whatever its file says now: nothing.
        assert!(!allows("read_file", "{}"));
        // A bare shell rule that reached the state some other way is still no rule.
        let bare = BTreeMap::from([("git-helper".to_string(), tokens(&["Bash"]))]);
        assert!(!pre_approved(
            &bare,
            &active,
            usable,
            &tools,
            &ToolCall::new("1", "shell", r#"{"command":"ls"}"#)
        ));
    }

    #[test]
    fn first_lines_are_short() {
        assert_eq!(first_line("one\ntwo"), "one");
        assert_eq!(first_line(&"x".repeat(100)).chars().count(), 80);
    }

    #[test]
    fn reads_are_cut_and_binary_refused() {
        let dir = discover::tests::temp("read");
        let text = dir.join("big.txt");
        std::fs::write(&text, "a".repeat(MAX_READ + 10)).unwrap();
        assert!(
            read_text(&text)
                .unwrap()
                .ends_with(&format!("[cut at {MAX_READ} bytes of {}]", MAX_READ + 10))
        );
        let binary = dir.join("x.bin");
        std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_text(&binary).unwrap_err().contains("not a text file"));
        assert!(read_text(&dir.join("missing")).unwrap_err().contains("does not exist"));
    }
}
