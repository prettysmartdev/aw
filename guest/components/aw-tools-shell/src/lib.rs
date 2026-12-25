//! A tool that runs a command line with the shell the hook is granted, or
//! one program with the arguments the model gives, in the first granted
//! directory, and answers with its output. A directory granted without a
//! `guest` path has the same path for the program as for the hook's other
//! tools.
//!
//! By default the tool is `shell`, and runs its `command` with `sh -c`:
//!
//! ```toml
//! [[hook]]
//! name = "shell"
//! kind = "tools"
//! path = "components/aw_tools_shell.wasm"
//! permissions = { process = ["sh"], env = ["PATH", "HOME"], fs = [{ host = "{cwd}", mode = "rw" }] }
//! limits = { call_timeout_ms = 120000 }
//! ```
//!
//! With `program`, the tool is named after the program and runs it directly,
//! without a shell, with its `args`, one item each: `{"args": ["build",
//! "--release"]}` runs `cargo build --release`. Only the granted program
//! starts, so no argument can start another one.
//!
//! ```toml
//! [[hook]]
//! name = "cargo"
//! kind = "tools"
//! path = "components/aw_tools_shell.wasm"
//! config = { program = ["cargo"] }
//! permissions = { process = ["cargo"], env = ["PATH", "HOME"], fs = [{ host = "{cwd}", mode = "rw" }] }
//! limits = { call_timeout_ms = 600000 }
//! ```
//!
//! The program runs natively with your rights: what it may do is decided by
//! the gate, not the sandbox. A command is killed when it runs past the
//! hook's `limits.call_timeout_ms`.

use std::path::Path;
use std::time::Instant;

use aw::prelude::*;
use aw::process::{Command, ExitStatus};
use aw::{Effect, OutputStream};
use futures::StreamExt;
use futures::stream;
use schemars::JsonSchema;
use serde::Deserialize;

mod live;

/// The most bytes of output the model sees: the start and the end of
/// longer output, where errors usually are.
const MAX_OUTPUT: usize = 30_000;

/// The hook's config, as the manifest gives it.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Config {
    /// The shell and its arguments, which the model's `command` string
    /// follows as one last argument; the program must be granted in
    /// `permissions.process`. Set `shell` or `program`, not both.
    #[config(default = ["sh", "-c"])]
    shell: Option<Vec<String>>,
    /// Instead of `shell`: one program, and any arguments that always come
    /// first, such as `["cargo"]`, that runs with the model's arguments,
    /// each as one argument and through no shell; the program must be
    /// granted in `permissions.process`. The tool is then named after the
    /// program and takes `args`, a list.
    program: Option<Vec<String>>,
    /// The tool's name; by default `shell`, or the program's file name with
    /// `program`.
    name: Option<String>,
    /// The directory commands run in, as the hook sees it; by default the
    /// first granted directory.
    cwd: Option<String>,
}

/// The hook.
#[derive(Deserialize)]
#[serde(try_from = "Config")]
struct Shell {
    /// The tool's name.
    name: String,
    /// What the tool runs.
    runs: Runs,
    /// The directory commands run in, if the config sets it.
    cwd: Option<String>,
}

/// What the tool runs: a program and the arguments that come before the
/// model's.
enum Runs {
    /// The model's command line, as one last argument.
    CommandLine(String, Vec<String>),
    /// The model's arguments, each as one argument.
    Args(String, Vec<String>),
}

impl TryFrom<Config> for Shell {
    type Error = String;

    fn try_from(config: Config) -> Result<Self, String> {
        let (runs, default_name) = match (config.shell, config.program) {
            (Some(_), Some(_)) => {
                return Err(
                    "set `shell` or `program`, not both: `program` runs one program with the model's \
                            arguments, `shell` runs a command line"
                        .to_string(),
                );
            }
            (None, Some(program)) => {
                let (program, args) = program
                    .split_first()
                    .ok_or("`program` is empty: give the program to run, such as [\"cargo\"]")?;
                let name = tool_name(program);
                (Runs::Args(program.clone(), args.to_vec()), name)
            }
            (shell, None) => {
                let shell = shell.unwrap_or_else(|| vec!["sh".to_string(), "-c".to_string()]);
                let (program, args) = shell
                    .split_first()
                    .ok_or("`shell` is empty: give the shell and its arguments, such as [\"sh\", \"-c\"]")?;
                (Runs::CommandLine(program.clone(), args.to_vec()), "shell".to_string())
            }
        };
        let name = config.name.unwrap_or(default_name);
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(format!(
                "`name` {name:?} is not a tool name: use letters, digits, `_` and `-`"
            ));
        }
        Ok(Shell {
            name,
            runs,
            cwd: config.cwd,
        })
    }
}

/// A tool name for `program`: its file name, with any character a tool
/// name can't have as `_`.
fn tool_name(program: &str) -> String {
    let file = Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.to_string());
    file.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect()
}

#[derive(Deserialize, JsonSchema)]
struct Run {
    /// The command line to run.
    command: String,
}

#[derive(Deserialize, JsonSchema)]
struct RunArgs {
    /// The arguments, one item each, without the program's name.
    args: Vec<String>,
}

#[aw::hook(permissions(process = ["sh"], env = ["PATH", "HOME"], fs = [{ mode = "rw" }]))]
impl Tools for Shell {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let spec = match &self.runs {
            Runs::CommandLine(..) => ToolSpec::new::<Run>(&self.name, self.description()),
            Runs::Args(..) => ToolSpec::new::<RunArgs>(&self.name, self.description()),
        };
        // A command can do anything.
        let mut tools = vec![spec.with_effect(Effect::Once)];
        tools.extend(next.list().await?);
        Ok(tools)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        if call.name != self.name {
            return next.call(call).await;
        }
        let command = match &self.runs {
            Runs::CommandLine(program, args) => call
                .args::<Run>()
                .map(|run| Command::new(program).args(args).arg(run.command)),
            Runs::Args(program, args) => call
                .args::<RunArgs>()
                .map(|run| Command::new(program).args(args).args(run.args)),
        };
        Ok(match command {
            Ok(command) => self.run(&call, command).await,
            Err(error) => ToolResult::error(&call.id, format!("invalid arguments for {}: {error}", self.name)),
        })
    }
}

impl Shell {
    fn description(&self) -> String {
        let cwd = match self.cwd() {
            Some(dir) => format!(" in {dir}"),
            None => String::new(),
        };
        let runs = match &self.runs {
            Runs::CommandLine(program, args) => {
                format!("Runs a command line with `{}`{cwd} and", join(program, args))
            }
            Runs::Args(program, args) => format!(
                "Runs `{}`{cwd} with the arguments in `args`, one item each, without a shell: \
                 quotes, globs, pipes and `;` reach it as plain text, and",
                join(program, args)
            ),
        };
        format!(
            "{runs} returns its output, standard output and error interleaved. \
             A command is killed when it runs longer than the hook's `limits.call_timeout_ms` in the \
             agent's manifest."
        )
    }

    fn cwd(&self) -> Option<String> {
        self.cwd.clone().or_else(|| aw::fs::granted_dirs().into_iter().next())
    }

    async fn run(&self, call: &ToolCall, mut command: Command) -> ToolResult {
        if let Some(dir) = self.cwd() {
            command = command.cwd(dir);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return ToolResult::error(&call.id, error.to_string()),
        };
        child.stdin = None;
        let pipes = [
            child.stdout.take().map(|pipe| (OutputStream::Stdout, pipe)),
            child.stderr.take().map(|pipe| (OutputStream::Stderr, pipe)),
        ]
        .into_iter()
        .flatten()
        .map(|(tag, pipe)| {
            stream::unfold(
                pipe,
                move |mut pipe| async move { Some(((tag, pipe.chunk().await?), pipe)) },
            )
            .boxed_local()
        });
        let progress = call.progress();
        let epoch = Instant::now();
        let read = live::read(
            stream::select_all(pipes),
            child.time_limit(),
            |report| match report {
                live::Report::Deadline(deadline) => progress.deadline(deadline),
                live::Report::Output(tag, text) => progress.output(tag, text),
            },
            || epoch.elapsed(),
            aw::sleep,
        );
        let (output, status) = futures::join!(read, child.wait());
        result(&call.id, &output, status)
    }
}

/// What the model is told about a command that wrote `output`, both pipes
/// merged, and ended with `status`.
fn result(call_id: &str, output: &str, status: ExitStatus) -> ToolResult {
    match status {
        ExitStatus::Exited(0) => ToolResult::ok(call_id, if output.is_empty() { "(no output)" } else { output }),
        ExitStatus::Exited(code) => {
            ToolResult::error(call_id, format!("{output}\n[exit code {code}]")).with_status(status.to_string())
        }
        ExitStatus::TimedOut(_) => ToolResult::error(
            call_id,
            format!(
                "{output}\n[{status}: the command was killed; the hook's `limits.call_timeout_ms` in the \
                     agent's manifest sets how long a command may run]"
            ),
        )
        .with_status(status.to_string()),
        _ => ToolResult::error(call_id, format!("{output}\n[{status}: the command was killed]"))
            .with_status(status.to_string()),
    }
}

/// `program` and `args`, as a command line shows them.
fn join(program: &str, args: &[String]) -> String {
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `output` without trailing whitespace, and with the middle left out when
/// it is longer than [`MAX_OUTPUT`].
#[cfg(test)]
fn truncate(output: &str) -> String {
    let output = output.trim_end();
    if output.len() <= MAX_OUTPUT {
        return output.to_string();
    }
    let head = floor(output, MAX_OUTPUT / 3);
    let tail = ceil(output, output.len() - (MAX_OUTPUT - head));
    format!(
        "{}\n[… {} bytes left out …]\n{}",
        &output[..head],
        tail - head,
        &output[tail..]
    )
}

/// The char boundary at or before `index`.
#[cfg(test)]
fn floor(text: &str, index: usize) -> usize {
    (0..=index).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0)
}

/// The char boundary at or after `index`.
#[cfg(test)]
fn ceil(text: &str, index: usize) -> usize {
    (index..=text.len())
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configure(config: &str) -> Result<Shell, String> {
        let config: Config = serde_json::from_str(config).map_err(|error| error.to_string())?;
        Shell::try_from(config)
    }

    #[test]
    fn the_default_is_a_shell_tool_running_sh() {
        let shell = configure("{}").unwrap();
        assert_eq!(shell.name, "shell");
        assert!(matches!(&shell.runs, Runs::CommandLine(program, args) if program == "sh" && args == &["-c"]));
    }

    #[test]
    fn a_program_is_named_after_its_file_and_takes_arguments() {
        let shell = configure(r#"{"program": ["/usr/bin/cargo", "+nightly"]}"#).unwrap();
        assert_eq!(shell.name, "cargo");
        assert!(
            matches!(&shell.runs, Runs::Args(program, args) if program == "/usr/bin/cargo" && args == &["+nightly"])
        );
        assert_eq!(tool_name("python3.12"), "python3_12");
        assert_eq!(
            configure(r#"{"program": ["cargo"], "name": "rust"}"#).unwrap().name,
            "rust"
        );
    }

    #[test]
    fn configs_that_cannot_work_say_why() {
        let both = configure(r#"{"shell": ["sh", "-c"], "program": ["cargo"]}"#)
            .err()
            .unwrap();
        assert!(both.contains("not both"), "{both}");
        assert!(
            configure(r#"{"program": []}"#)
                .err()
                .unwrap()
                .contains("`program` is empty")
        );
        assert!(
            configure(r#"{"shell": []}"#)
                .err()
                .unwrap()
                .contains("`shell` is empty")
        );
        assert!(
            configure(r#"{"name": "my tool"}"#)
                .err()
                .unwrap()
                .contains("not a tool name")
        );
    }

    /// The model's result for each way a command can end, and for output
    /// long enough to be cut, byte for byte.
    #[test]
    fn the_models_result_is_unchanged() {
        let long_a = format!("{}{}", "a".repeat(MAX_OUTPUT), "é".repeat(MAX_OUTPUT));
        let long_b = format!("x{}c\n\n", "é".repeat(20_000));
        /// Output, how the command ended, whether it is an error, the text
        /// and the status the user sees.
        type Case = (Vec<u8>, ExitStatus, bool, String, Option<&'static str>);
        let cases: Vec<Case> = vec![
            (b"hi\n".to_vec(), ExitStatus::Exited(0), false, "hi".into(), None),
            (Vec::new(), ExitStatus::Exited(0), false, "(no output)".into(), None),
            (
                b"  \n\t\n".to_vec(),
                ExitStatus::Exited(0),
                false,
                "(no output)".into(),
                None,
            ),
            (
                b"bad \xff\n".to_vec(),
                ExitStatus::Exited(0),
                false,
                "bad \u{fffd}".into(),
                None,
            ),
            (
                b"no such test\n".to_vec(),
                ExitStatus::Exited(101),
                true,
                "no such test\n[exit code 101]".into(),
                Some("exit 101"),
            ),
            (
                b"started\n".to_vec(),
                ExitStatus::TimedOut(200),
                true,
                "started\n[timed out after 200ms: the command was killed; the hook's `limits.call_timeout_ms` in \
                 the agent's manifest sets how long a command may run]"
                    .into(),
                Some("timed out after 200ms"),
            ),
            (
                Vec::new(),
                ExitStatus::Killed,
                true,
                "\n[killed: the command was killed]".into(),
                Some("killed"),
            ),
            (
                long_a.into_bytes(),
                ExitStatus::Exited(0),
                false,
                format!(
                    "{}\n[… 60000 bytes left out …]\n{}",
                    "a".repeat(10_000),
                    "é".repeat(10_000)
                ),
                None,
            ),
            (
                long_b.into_bytes(),
                ExitStatus::Exited(2),
                true,
                format!(
                    "x{}\n[… 10002 bytes left out …]\n{}c\n[exit code 2]",
                    "é".repeat(4_999),
                    "é".repeat(10_000)
                ),
                Some("exit 2"),
            ),
        ];
        for (output, status, is_error, text, shown) in cases {
            let mut merged = live::Output::default();
            merged.push(&output);
            let got = result("call_1", &merged.finish(), status);
            let mut expected = if is_error {
                ToolResult::error("call_1", text)
            } else {
                ToolResult::ok("call_1", text)
            };
            if let Some(shown) = shown {
                expected = expected.with_status(shown);
            }
            assert_eq!(got, expected, "{status}");
        }
    }

    #[test]
    fn short_output_is_kept() {
        assert_eq!(truncate("hello\n\n"), "hello");
    }

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let output = format!("{}{}", "a".repeat(MAX_OUTPUT), "é".repeat(MAX_OUTPUT));
        let truncated = truncate(&output);
        assert!(truncated.starts_with(&"a".repeat(MAX_OUTPUT / 3)));
        assert!(truncated.ends_with('é'));
        assert!(truncated.contains("bytes left out"));
        assert!(truncated.len() < MAX_OUTPUT + 100);
    }
}
