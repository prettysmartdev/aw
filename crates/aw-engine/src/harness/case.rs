//! Test case files: a hook crate's `tests/<case>.toml`, run against the
//! hook and compared with `tests/<case>.golden`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::Key;
use crate::hooks::{
    CheckRequest, Event, Message, ModelEvent, Part, Question, Request, ResultPart, Role, StopReason, ToolActivity,
    ToolCall, ToolResult, ToolRun, ToolSpec, Usage,
};
use aw_data::{FileAction, HookKind, SourceFile};
use serde::Deserialize;

use super::error::HarnessError;
use super::run::{Harness, LiveModel, Running};
use super::terminal::ScriptedTerminal;
use super::transcript::Transcript;

/// How to run test cases.
#[derive(Default)]
pub struct CaseOptions<'a> {
    /// Where compiled code is cached; a temporary directory when unset.
    pub cache_dir: Option<PathBuf>,
    /// A live model to record transcripts and goldens with, instead of
    /// replaying them.
    pub live_model: Option<&'a LiveModel>,
    /// The `PATH` that programs a case grants are found on. Without one, only
    /// programs granted by absolute path start.
    pub path: Option<String>,
}

/// How a test case went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaseOutcome {
    /// The calls matched the golden file.
    Passed,
    /// There was no golden file, or a live model was recording: the golden
    /// file (and the transcript, when recording) was written.
    Recorded,
    /// The calls differ from the golden file.
    Failed {
        /// The differing lines, `-` as golden and `+` as now.
        diff: String,
    },
}

/// The test case files of the hook crate in `crate_dir`: `tests/*.toml`,
/// sorted.
pub fn find_cases(crate_dir: &Path) -> Result<Vec<PathBuf>, HarnessError> {
    let dir = crate_dir.join("tests");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(HarnessError::io(FileAction::Read, &dir)(source)),
    };
    let mut cases = Vec::new();
    for entry in entries {
        let path = entry.map_err(HarnessError::io(FileAction::Read, &dir))?.path();
        if path.extension().is_some_and(|ext| ext == "toml") {
            cases.push(path);
        }
    }
    cases.sort();
    Ok(cases)
}

/// Runs the test case at `case` against `component` and compares the
/// record of its calls with the case's golden file.
pub async fn run_case(component: &Path, case: &Path, options: &CaseOptions<'_>) -> Result<CaseOutcome, HarnessError> {
    let text = std::fs::read_to_string(case).map_err(HarnessError::io(FileAction::Read, case))?;
    let file = SourceFile::new(case, text);
    let raw: RawCase = toml::from_str(file.text()).map_err(|error| HarnessError::InvalidCase {
        message: format!("invalid test case: {}", error.message()),
        location: file.location(error.span().unwrap_or(0..0)),
    })?;
    let invalid = |message: String| HarnessError::InvalidCase {
        message,
        location: file.location(0..0),
    };
    let golden = case.with_extension("golden");
    let transcript_path = case.with_extension("transcript.json");
    let transcript = if transcript_path.is_file() {
        Transcript::load(&transcript_path)?
    } else {
        Transcript::from_replies(raw.replies.iter().cloned())
    };
    let work_dir = tempfile::tempdir().map_err(HarnessError::io(FileAction::Create, std::env::temp_dir()))?;
    for (name, contents) in &raw.files {
        if !stays_inside(name) {
            let span = file
                .text()
                .find(&format!("\"{name}\""))
                .map_or(0..0, |at| at..at + name.len() + 2);
            return Err(HarnessError::InvalidCase {
                message: format!(
                    "`files` names `{name}`, which is not inside the hook's directory: name files by relative paths without `..`, as in `src/main.rs`"
                ),
                location: file.location(span),
            });
        }
        let path = work_dir.path().join(name);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(HarnessError::io(FileAction::Create, dir))?;
        }
        std::fs::write(&path, contents).map_err(HarnessError::io(FileAction::Write, &path))?;
    }
    let keys = raw
        .keys
        .iter()
        .map(|key| {
            parse_key(key)
                .ok_or_else(|| {
                    invalid(format!(
                        "unknown key `{key}`: use one character, `enter`, `escape`, `tab`, an arrow such as `up`, or a key name such as `backspace`"
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut terminal = ScriptedTerminal::chat(raw.input.iter().cloned()).keys(keys);
    if let Some(stdin) = &raw.stdin {
        terminal = terminal.stdio(stdin.iter().cloned());
    }
    let mut harness = Harness::load(component)?
        .with_config(raw.config.clone())
        .with_permissions(raw.permissions.clone())
        .with_limits(raw.limits.clone())
        .with_input(raw.input.iter().cloned())
        .with_terminal(terminal)
        .with_conversation(raw.conversation.iter().map(RawMessage::message).collect())
        .work_dir(work_dir.path());
    if let Some(kind) = &raw.kind {
        let kind = kind
            .parse()
            .map_err(|_| invalid(format!("unknown hook kind `{kind}`")))?;
        harness = harness.kind(kind);
    }
    if let Some(dir) = &options.cache_dir {
        harness = harness.cache_dir(dir);
    }
    if let Some(path) = &options.path {
        harness = harness.with_var("PATH", path);
    }
    for tool in &raw.tools {
        harness = harness.with_tool(tool.spec(), tool.result.clone());
    }
    harness = match options.live_model {
        Some(model) => harness.with_live_model(model),
        None => harness.with_model(transcript),
    };
    let mut running = harness.start().await?;
    let calls = if raw.call.is_empty() {
        vec![RawCall::default_for(running.kind()?)]
    } else {
        raw.call.clone()
    };
    for call in &calls {
        call.run(&mut running, &raw.tools).await.map_err(invalid)?;
    }
    let mut actual = running.record();
    if let Some(screen) = running.screen().filter(|screen| !screen.trim().is_empty()) {
        actual.push_str("--- screen\n");
        actual.push_str(&screen);
        if !screen.ends_with('\n') {
            actual.push('\n');
        }
    }
    let recorded = running.transcript();
    running.stop().await;
    if options.live_model.is_some() {
        recorded.save(&transcript_path)?;
        write(&golden, &actual)?;
        return Ok(CaseOutcome::Recorded);
    }
    match std::fs::read_to_string(&golden) {
        Ok(expected) if expected == actual => Ok(CaseOutcome::Passed),
        Ok(expected) => Ok(CaseOutcome::Failed {
            diff: diff(&expected, &actual),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write(&golden, &actual)?;
            Ok(CaseOutcome::Recorded)
        }
        Err(source) => Err(HarnessError::io(FileAction::Read, &golden)(source)),
    }
}

fn write(path: &Path, text: &str) -> Result<(), HarnessError> {
    aw_data::write_atomic(path, text.as_bytes()).map_err(HarnessError::io(FileAction::Write, path))
}

/// Whether `name` is a relative path that stays inside the directory it is
/// joined to: no root, no drive and no `..`.
fn stays_inside(name: &str) -> bool {
    let path = Path::new(name);
    !name.is_empty()
        && path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_) | std::path::Component::CurDir))
        && path
            .components()
            .any(|part| matches!(part, std::path::Component::Normal(_)))
}

fn parse_key(key: &str) -> Option<Key> {
    Key::from_name(key)
}

/// The lines that differ, as `-` golden and `+` now, with their line
/// numbers; at most 20.
fn diff(expected: &str, actual: &str) -> String {
    let expected: Vec<&str> = expected.lines().collect();
    let actual: Vec<&str> = actual.lines().collect();
    let mut text = String::new();
    let mut shown = 0;
    for line in 0..expected.len().max(actual.len()) {
        let (old, new) = (expected.get(line), actual.get(line));
        if old == new {
            continue;
        }
        if shown == 20 {
            text.push_str("…\n");
            break;
        }
        shown += 1;
        if let Some(old) = old {
            text.push_str(&format!("{:>4} - {old}\n", line + 1));
        }
        if let Some(new) = new {
            text.push_str(&format!("{:>4} + {new}\n", line + 1));
        }
    }
    text
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCase {
    kind: Option<String>,
    #[serde(default)]
    config: toml::Table,
    #[serde(default)]
    permissions: toml::Table,
    #[serde(default)]
    limits: toml::Table,
    #[serde(default)]
    input: Vec<String>,
    #[serde(default)]
    keys: Vec<String>,
    /// Stdin lines: the case runs in stdio mode (`aw -s`).
    stdin: Option<Vec<String>>,
    #[serde(default)]
    replies: Vec<String>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    tools: Vec<RawTool>,
    #[serde(default)]
    conversation: Vec<RawMessage>,
    #[serde(default)]
    call: Vec<RawCall>,
}

/// A text message the conversation starts with.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMessage {
    role: RawRole,
    text: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawRole {
    User,
    Assistant,
}

impl RawMessage {
    fn message(&self) -> Message {
        Message {
            role: match self.role {
                RawRole::User => Role::User,
                RawRole::Assistant => Role::Assistant,
            },
            parts: vec![Part::Text(self.text.clone())],
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "object_schema")]
    schema: String,
    #[serde(default = "ok")]
    result: String,
}

fn object_schema() -> String {
    r#"{"type":"object"}"#.to_string()
}

fn ok() -> String {
    "ok".to_string()
}

impl RawTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.schema.clone(),
            ext: Vec::new(),
        }
    }
}

/// One call of a case: exactly one field is set.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawCall {
    run: Option<bool>,
    next: Option<bool>,
    prepare: Option<RawRequest>,
    complete: Option<RawRequest>,
    models: Option<bool>,
    list: Option<bool>,
    call: Option<RawToolCall>,
    check: Option<RawToolCall>,
    ask: Option<RawQuestion>,
    render: Option<RawRender>,
    notify: Option<String>,
    notify_tool: Option<RawToolRun>,
    /// A line the user types, run through the session's commands.
    command: Option<String>,
    /// List every command, as `/help` does.
    commands: Option<bool>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRequest {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    system: Vec<String>,
    /// Offer the case's tools.
    #[serde(default)]
    tools: bool,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawToolCall {
    name: String,
    #[serde(default = "no_arguments")]
    arguments: String,
}

fn no_arguments() -> String {
    "{}".to_string()
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawToolRun {
    name: String,
    #[serde(default = "no_arguments")]
    arguments: String,
    #[serde(default = "ok")]
    result: String,
    #[serde(default)]
    error: bool,
    status: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuestion {
    text: String,
    #[serde(default)]
    choices: Vec<(String, String)>,
    default: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRender {
    text: String,
    /// The completion's usage, sent before it stops.
    usage: Option<RawUsage>,
}

/// A completion's usage in a case: token counts, the model and provider,
/// and the cost the provider reported.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawUsage {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    reasoning: Option<u64>,
    model: Option<String>,
    provider: Option<String>,
    cost: Option<f64>,
}

impl From<&RawUsage> for Usage {
    fn from(raw: &RawUsage) -> Self {
        Usage {
            input_tokens: raw.input,
            output_tokens: raw.output,
            cache_read_tokens: raw.cache_read,
            cache_write_tokens: raw.cache_write,
            model: raw.model.clone(),
            cost_usd: raw.cost,
            reasoning_tokens: raw.reasoning,
            ext: raw
                .provider
                .iter()
                .map(|provider| {
                    (
                        "aw.provider".to_string(),
                        serde_json::Value::from(provider.as_str()).to_string(),
                    )
                })
                .collect(),
        }
    }
}

impl RawCall {
    /// The call a case without `[[call]]` makes: the kind's main function
    /// with a short prompt.
    fn default_for(kind: HookKind) -> Self {
        let hello = || {
            Some(RawRequest {
                prompt: "Hello".to_string(),
                ..RawRequest::default()
            })
        };
        let call = || {
            Some(RawToolCall {
                name: "read_file".to_string(),
                arguments: r#"{"path":"README.md"}"#.to_string(),
            })
        };
        match kind {
            HookKind::Driver => Self {
                run: Some(true),
                ..Self::default()
            },
            HookKind::Input => Self {
                next: Some(true),
                ..Self::default()
            },
            HookKind::Context => Self {
                prepare: hello(),
                ..Self::default()
            },
            HookKind::Model => Self {
                complete: hello(),
                ..Self::default()
            },
            HookKind::Tools => Self {
                list: Some(true),
                ..Self::default()
            },
            HookKind::Gate => Self {
                check: call(),
                ..Self::default()
            },
            HookKind::Prompt => Self {
                ask: Some(RawQuestion {
                    text: "Continue?".to_string(),
                    choices: vec![("y".into(), "yes".into()), ("n".into(), "no".into())],
                    default: Some("n".to_string()),
                }),
                ..Self::default()
            },
            HookKind::Output => Self {
                render: Some(RawRender {
                    text: "Hello".to_string(),
                    usage: None,
                }),
                ..Self::default()
            },
        }
    }

    /// Makes the call. The hook's answer goes into the record; an `Err` is a
    /// mistake in the case.
    async fn run(&self, hook: &mut Running, tools: &[RawTool]) -> Result<(), String> {
        let given = [
            self.run.is_some(),
            self.next.is_some(),
            self.prepare.is_some(),
            self.complete.is_some(),
            self.models.is_some(),
            self.list.is_some(),
            self.call.is_some(),
            self.check.is_some(),
            self.ask.is_some(),
            self.render.is_some(),
            self.notify.is_some(),
            self.notify_tool.is_some(),
            self.command.is_some(),
            self.commands.is_some(),
        ];
        if given.iter().filter(|given| **given).count() != 1 {
            return Err("each [[call]] sets exactly one of run, next, prepare, complete, models, list, call, check, ask, render, notify, notify-tool, command, commands".to_string());
        }
        let request = |raw: &RawRequest| Request {
            system: raw.system.clone(),
            messages: vec![Message {
                role: Role::User,
                parts: vec![Part::Text(raw.prompt.clone())],
            }],
            tools: if raw.tools {
                tools.iter().map(RawTool::spec).collect()
            } else {
                Vec::new()
            },
            params: Vec::new(),
            meta: Vec::new(),
        };
        let tool_call = |raw: &RawToolCall| ToolCall {
            id: "call-1".to_string(),
            name: raw.name.clone(),
            arguments: raw.arguments.clone(),
        };
        if let Some(line) = &self.command {
            let _ = hook.command(line).await;
        } else if self.commands.is_some() {
            let _ = hook.commands().await;
        } else if self.run.is_some() {
            let _ = hook.run().await;
        } else if self.next.is_some() {
            let _ = hook.next().await;
        } else if let Some(raw) = &self.prepare {
            let _ = hook.prepare(request(raw)).await;
        } else if let Some(raw) = &self.complete {
            let _ = hook.complete(request(raw)).await;
        } else if self.models.is_some() {
            let _ = hook.models().await;
        } else if self.list.is_some() {
            let _ = hook.list().await;
        } else if let Some(raw) = &self.call {
            let _ = hook.call_tool(tool_call(raw)).await;
        } else if let Some(raw) = &self.check {
            let request = CheckRequest {
                call: tool_call(raw),
                spec: tools.iter().find(|tool| tool.name == raw.name).map(RawTool::spec),
                origin: None,
                ext: Vec::new(),
            };
            let _ = hook.check(request).await;
        } else if let Some(raw) = &self.ask {
            let question = Question {
                text: raw.text.clone(),
                choices: raw
                    .choices
                    .iter()
                    .map(|(key, label)| crate::hooks::Choice {
                        key: key.clone(),
                        label: label.clone(),
                    })
                    .collect(),
                default_key: raw.default.clone(),
                source: None,
                ext: Vec::new(),
            };
            let _ = hook.ask(question).await;
        } else if let Some(raw) = &self.render {
            let mut events = vec![ModelEvent::TextDelta(raw.text.clone())];
            events.extend(raw.usage.as_ref().map(|usage| ModelEvent::Usage(usage.into())));
            events.push(ModelEvent::Stop(StopReason::EndTurn));
            let _ = hook.render(events).await;
        } else if let Some(raw) = &self.notify_tool {
            // The harness plays the host, which reports a driver's call
            // `started` once the gates allow it and `finished` when it
            // returns, timed.
            let call = ToolCall {
                id: "call-1".to_string(),
                name: raw.name.clone(),
                arguments: raw.arguments.clone(),
            };
            let _ = hook.notify(Event::Tool(ToolActivity::Started(call.clone()))).await;
            let result = ToolResult {
                call_id: call.id.clone(),
                content: vec![ResultPart::Text(raw.result.clone())],
                is_error: raw.error,
                status: raw.status.clone(),
                ext: Vec::new(),
            };
            let _ = hook
                .notify(Event::Tool(ToolActivity::Finished(ToolRun {
                    call,
                    result,
                    duration_ms: 0,
                })))
                .await;
        } else if let Some(event) = &self.notify {
            let event = match event.as_str() {
                "session-start" => Event::SessionStart,
                "session-end" => Event::SessionEnd,
                "turn-start" => Event::TurnStart,
                "turn-end" => Event::TurnEnd,
                other => {
                    return Err(format!(
                        "unknown event `{other}`: use session-start, session-end, turn-start or turn-end, or notify-tool for a tool call"
                    ));
                }
            };
            let _ = hook.notify(event).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_show_changed_lines() {
        assert_eq!(diff("a\nb\nc\n", "a\nx\nc\nd\n"), "   2 - b\n   2 + x\n   4 + d\n");
    }

    #[test]
    fn keys() {
        assert_eq!(parse_key("y"), Some(Key::Char('y')));
        assert_eq!(parse_key("enter"), Some(Key::Enter));
        assert_eq!(parse_key("down"), Some(Key::Down));
        assert_eq!(parse_key("backspace"), Some(Key::Named(crate::NamedKey::Backspace)));
        assert_eq!(parse_key("yes"), None);
    }

    #[test]
    fn case_files_stay_in_the_work_directory() {
        for inside in ["notes.txt", "src/main.rs", "./a/b", "a/./b"] {
            assert!(stays_inside(inside), "{inside}");
        }
        for outside in ["", ".", "/etc/passwd", "../escape", "a/../../b", "a/..", "//x"] {
            assert!(!stays_inside(outside), "{outside}");
        }
    }

    #[tokio::test]
    async fn a_case_writing_outside_its_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["../escaped.txt", "/tmp/escaped.txt"] {
            let case = dir.path().join("case.toml");
            std::fs::write(&case, format!("[files]\n\"{name}\" = \"x\"\n")).unwrap();
            let error = run_case(&dir.path().join("hook.wasm"), &case, &CaseOptions::default())
                .await
                .unwrap_err();
            let HarnessError::InvalidCase { message, location } = error else {
                panic!("unexpected {error:?}");
            };
            assert!(message.contains("not inside the hook's directory"), "{message}");
            assert_eq!((location.line, location.column), (2, 1), "{name}");
        }
        assert!(!dir.path().join("escaped.txt").exists());
    }
}
