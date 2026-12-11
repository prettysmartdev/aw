//! A `shell` tool that runs a command line with the shell the hook is
//! granted, in the first granted directory, and answers with its output.
//!
//! ```toml
//! [[hook]]
//! name = "shell"
//! kind = "tools"
//! path = "components/aw_tools_shell.wasm"
//! permissions = { process = ["sh"], env = ["PATH", "HOME"], fs = [{ host = "{cwd}", guest = "/work", mode = "rw" }] }
//! limits = { call_timeout_ms = 120000 }
//! ```
//!
//! The shell runs natively with your rights: what it may do is decided by
//! the gate, not the sandbox. A command is killed when it runs past the
//! hook's `limits.call_timeout_ms`.

use aw::prelude::*;
use aw::process::{Command, ExitStatus};
use futures::StreamExt;
use futures::stream;
use schemars::JsonSchema;
use serde::Deserialize;

/// The most bytes of output the model sees: the start and the end of
/// longer output, where errors usually are.
const MAX_OUTPUT: usize = 30_000;

/// The hook's config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shell {
    /// The program and the arguments the command line follows; the program
    /// must be granted in `permissions.process`.
    #[serde(default = "sh")]
    shell: Vec<String>,
    /// The directory commands run in; by default the first granted
    /// directory.
    cwd: Option<String>,
}

fn sh() -> Vec<String> {
    vec!["sh".to_string(), "-c".to_string()]
}

#[derive(Deserialize, JsonSchema)]
struct Run {
    /// The command line to run.
    command: String,
}

#[aw::hook(permissions(process = ["sh"], env = ["PATH", "HOME"], fs = [{ guest = "/work", mode = "rw" }]))]
impl Tools for Shell {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let mut tools = vec![ToolSpec::new::<Run>("shell", self.description())];
        tools.extend(next.list().await?);
        Ok(tools)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<CallOutcome> {
        if call.name != "shell" {
            return next.call(call).await;
        }
        let result = match call.args::<Run>() {
            Ok(args) => self.run(&call.id, &args.command).await,
            Err(error) => ToolResult::error(&call.id, format!("invalid arguments for shell: {error}")),
        };
        Ok(CallOutcome::Handled(result))
    }
}

impl Shell {
    fn description(&self) -> String {
        let cwd = match self.cwd() {
            Some(dir) => format!(" in {dir}"),
            None => String::new(),
        };
        format!(
            "Runs a command line with `{}`{cwd} and returns its output, standard output and error interleaved. \
             Commands that run too long are killed.",
            self.shell.join(" ")
        )
    }

    fn cwd(&self) -> Option<String> {
        self.cwd.clone().or_else(|| aw::fs::granted_dirs().into_iter().next())
    }

    async fn run(&self, call_id: &str, command_line: &str) -> ToolResult {
        let Some((program, args)) = self.shell.split_first() else {
            return ToolResult::error(call_id, "the hook's `shell` config is empty");
        };
        let mut command = Command::new(program).args(args).arg(command_line);
        if let Some(dir) = self.cwd() {
            command = command.cwd(dir);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return ToolResult::error(call_id, error.to_string()),
        };
        child.stdin = None;
        let pipes = [child.stdout.take(), child.stderr.take()]
            .into_iter()
            .flatten()
            .map(|pipe| {
                stream::unfold(pipe, |mut pipe| async move { Some((pipe.chunk().await?, pipe)) }).boxed_local()
            });
        let read = stream::select_all(pipes).concat();
        let (output, status) = futures::join!(read, child.wait());
        let output = truncate(&String::from_utf8_lossy(&output));
        match status {
            ExitStatus::Exited(0) => ToolResult::ok(call_id, if output.is_empty() { "(no output)" } else { &output }),
            ExitStatus::Exited(code) => {
                ToolResult::error(call_id, format!("{output}\n[exit code {code}]")).with_status(status.to_string())
            }
            ExitStatus::Killed | ExitStatus::TimedOut(_) => {
                ToolResult::error(call_id, format!("{output}\n[{status}: the command was killed]"))
                    .with_status(status.to_string())
            }
        }
    }
}

/// `output` without trailing whitespace, and with the middle left out when
/// it is longer than [`MAX_OUTPUT`].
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
fn floor(text: &str, index: usize) -> usize {
    (0..=index).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0)
}

/// The char boundary at or after `index`.
fn ceil(text: &str, index: usize) -> usize {
    (index..=text.len())
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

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
