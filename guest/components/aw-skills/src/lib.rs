//! Agent Skills: lists the skills in the granted directories for the
//! model, activates them when the model calls `skill_activate` or the user
//! types `/<skill>`, reads the files inside them, and optionally lets an
//! active skill's `allowed-tools` skip the gates below.
//!
//! ```toml
//! [[hook]]
//! name = "skills"
//! source = "aw:skills@0.1"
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

use aw::State;
use aw::commands::{CommandSpec, Outcome};
use aw::prelude::*;
use serde::Deserialize;

use crate::discover::{Found, Scanner};

/// The skills the model or the user activated this session.
const ACTIVE: State<BTreeSet<String>> = State::new("active");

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
    /// Lets an active skill's `allowed-tools` skip the gates below.
    #[setting(default = false)]
    #[serde(default)]
    allowed_tools: bool,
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
        let roots = discover::roots(&aw::fs::granted_dirs(), &self.dirs);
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
        ToolSpec::with_schema("skill_activate", description, schema.to_string())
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
        match Self::activate(&skill.front.name) {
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
                Ok(Outcome::done("no skill is active now"))
            }
            (Some("off"), Some(name), None) => {
                let mut removed = false;
                ACTIVE.update(|active| removed = active.remove(name))?;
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
            let roots = discover::roots(&aw::fs::granted_dirs(), &self.dirs);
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
            for skill in &found.skills {
                let (_, unmapped) = allowed::rules(&skill.front.allowed_tools, &tools);
                if !unmapped.is_empty() {
                    text.push_str(&format!(
                        "{}: allowed-tools ignored, no aw tool for: {}\n",
                        skill.front.name,
                        unmapped.join(" ")
                    ));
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
        let active = Self::active();
        if active.is_empty() {
            return next.check(request).await;
        }
        let found = self.skills();
        let tools = self.tool_names();
        let allowed = found
            .skills
            .iter()
            .filter(|skill| active.contains(&skill.front.name))
            .any(|skill| {
                let (rules, _) = allowed::rules(&skill.front.allowed_tools, &tools);
                allowed::allows(&rules, &request.call.name, &request.call.arguments)
            });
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
        Self::activate(&skill.front.name)?;
        let message = if args.is_empty() {
            format!("Use the {} skill.", skill.front.name)
        } else {
            args.to_string()
        };
        Ok(Outcome::submit(message))
    }
}

aw::export_commands!(Skills);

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
