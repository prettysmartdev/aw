//! Starting programs over `aw:host/process`.
//!
//! A hook may start only the programs its manifest entry grants in
//! `permissions.process`, named exactly as granted: `git` is a program found
//! on `PATH`, `/usr/bin/git` a path. There is no shell: arguments are passed
//! as they are. The program sees only the variables the hook is granted in
//! `permissions.env`, plus those set with [`Command::env`]. [`Child::wait`]
//! waits at most the hook's `limits.call_timeout_ms`, then kills the program,
//! and a program still running when its [`Child`] is dropped is killed.
//!
//! ```no_run
//! # async fn demo() -> aw::Result<()> {
//! use aw::process::Command;
//!
//! let output = Command::new("git").args(["status", "--short"]).output().await?;
//! if output.status.success() {
//!     aw::log!(info, "{}", String::from_utf8_lossy(&output.stdout));
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Talk to a long-running program over its input and output:
//!
//! ```no_run
//! # async fn demo() -> aw::Result<()> {
//! let mut child = aw::process::Command::new("cat").spawn()?;
//! if let (Some(stdin), Some(stdout)) = (&mut child.stdin, &mut child.stdout) {
//!     stdin.write_all(b"hello\n").await?;
//!     assert_eq!(stdout.line().await.as_deref(), Some("hello"));
//! }
//! # Ok(())
//! # }
//! ```

use std::fmt;

use wit_bindgen::{StreamReader, StreamResult, StreamWriter};

use crate::bindings::aw::host::process as wit;
use crate::bindings::wit_stream;

/// How many bytes one read of an output asks for.
const CHUNK: usize = 8 * 1024;

/// A program to start, built and then started with [`Command::spawn`] or
/// [`Command::output`].
///
/// Its `Debug` output names the environment variables and never prints
/// their values, which may be secrets the host resolved into the hook's
/// config.
#[derive(Clone)]
pub struct Command {
    program: String,
    args: Vec<String>,
    cwd: Option<String>,
    env: Vec<(String, String)>,
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<String> = self.env.iter().map(|(name, _)| format!("{name}=<redacted>")).collect();
        f.debug_struct("Command")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &env)
            .finish()
    }
}

/// A started program.
pub struct Child {
    /// Writes to the program's input. Dropping it closes the input.
    pub stdin: Option<Stdin>,
    /// Reads the program's output.
    pub stdout: Option<Pipe>,
    /// Reads the program's error output.
    pub stderr: Option<Pipe>,
    child: wit::Child,
}

/// A program's input.
pub struct Stdin(StreamWriter<u8>);

/// A program's output or error output, read as it arrives.
pub struct Pipe {
    stream: StreamReader<u8>,
    buffered: Vec<u8>,
    ended: bool,
}

/// Everything a finished program wrote, and how it ended.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// How the program ended.
    pub status: ExitStatus,
    /// What it wrote to its output.
    pub stdout: Vec<u8>,
    /// What it wrote to its error output.
    pub stderr: Vec<u8>,
}

impl Output {
    /// What a program that ended with `status` wrote, as a test builds it.
    pub fn new(status: ExitStatus, stdout: impl Into<Vec<u8>>, stderr: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }
}

/// How a program ended.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    /// It exited with this code.
    Exited(i32),
    /// It was killed, by [`Child::kill`] or a signal.
    Killed,
    /// It ran past the hook's deadline, in milliseconds, and was killed.
    TimedOut(u64),
}

/// Why a program could not be started or talked to.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessError {
    /// The hook's grants do not allow it: the program, the working directory
    /// or a variable.
    NotAllowed(String),
    /// The program could not be started.
    SpawnFailed(String),
    /// The program closed its input.
    Closed,
}

impl Command {
    /// A command that runs `program`, named as the hook's grant names it.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
        }
    }

    /// Adds an argument.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Adds arguments.
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Runs the program in `dir`, a path inside a directory the hook is
    /// granted. Without one it runs where aw was started.
    pub fn cwd(mut self, dir: impl Into<String>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Sets a variable for the program, over the hook's granted ones.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// Starts the program.
    pub fn spawn(&self) -> Result<Child, ProcessError> {
        let (stdin, input) = wit_stream::new::<u8>();
        let command = wit::Command {
            program: self.program.clone(),
            args: self.args.clone(),
            cwd: self.cwd.clone(),
            env: self.env.clone(),
        };
        let child = wit::spawn(&command, input).map_err(ProcessError::from)?;
        Ok(Child {
            stdin: Some(Stdin(stdin)),
            stdout: child.take_stdout().map(Pipe::new),
            stderr: child.take_stderr().map(Pipe::new),
            child,
        })
    }

    /// Runs the program with no input, and collects its output.
    pub async fn output(&self) -> Result<Output, ProcessError> {
        let mut child = self.spawn()?;
        child.stdin = None;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // Waiting alongside the reads starts the deadline, so a program that
        // never closes its output is still killed.
        let (stdout, stderr, status) = futures::join!(read_all(stdout), read_all(stderr), child.wait());
        Ok(Output { status, stdout, stderr })
    }
}

async fn read_all(pipe: Option<Pipe>) -> Vec<u8> {
    match pipe {
        Some(pipe) => pipe.bytes().await,
        None => Vec::new(),
    }
}

impl Child {
    /// The time limit in milliseconds that [`Child::wait`] applies.
    pub fn time_limit(&self) -> u64 {
        self.child.time_limit()
    }

    /// Closes the program's input and waits for it to end, at most the
    /// hook's `limits.call_timeout_ms` from now: then the program is killed.
    /// Read its output while waiting, or a program that fills its output
    /// pipe never ends.
    pub async fn wait(&mut self) -> ExitStatus {
        self.stdin = None;
        self.child.wait().await.into()
    }

    /// Kills the program.
    pub fn kill(&self) {
        self.child.kill();
    }
}

impl Stdin {
    /// Writes all of `bytes`.
    pub async fn write_all(&mut self, bytes: &[u8]) -> Result<(), ProcessError> {
        let rest = self.0.write_all(bytes.to_vec()).await;
        if rest.is_empty() {
            Ok(())
        } else {
            Err(ProcessError::Closed)
        }
    }
}

impl Pipe {
    fn new(stream: StreamReader<u8>) -> Self {
        Self {
            stream,
            buffered: Vec::new(),
            ended: false,
        }
    }

    /// The next part of the output, or `None` at its end.
    pub async fn chunk(&mut self) -> Option<Vec<u8>> {
        if !self.buffered.is_empty() {
            return Some(std::mem::take(&mut self.buffered));
        }
        self.read().await
    }

    /// The next line, without its line ending, or `None` at the end of the
    /// output. Invalid UTF-8 is replaced; a last line without a line ending
    /// is still a line.
    pub async fn line(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.buffered.iter().position(|&byte| byte == b'\n') {
                let mut line = self.buffered.drain(..=end).collect::<Vec<_>>();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Some(String::from_utf8_lossy(&line).into_owned());
            }
            match self.read().await {
                Some(bytes) => self.buffered.extend(bytes),
                None if self.buffered.is_empty() => return None,
                None => return Some(String::from_utf8_lossy(&std::mem::take(&mut self.buffered)).into_owned()),
            }
        }
    }

    /// All the rest of the output.
    pub async fn bytes(mut self) -> Vec<u8> {
        let mut all = std::mem::take(&mut self.buffered);
        while let Some(bytes) = self.read().await {
            all.extend(bytes);
        }
        all
    }

    async fn read(&mut self) -> Option<Vec<u8>> {
        while !self.ended {
            let (result, bytes) = self.stream.read(Vec::with_capacity(CHUNK)).await;
            match result {
                StreamResult::Complete(_) if !bytes.is_empty() => return Some(bytes),
                StreamResult::Complete(_) => {}
                StreamResult::Dropped | StreamResult::Cancelled => self.ended = true,
            }
        }
        None
    }
}

impl ExitStatus {
    /// Whether the program exited with code 0.
    pub fn success(self) -> bool {
        self == ExitStatus::Exited(0)
    }
}

impl From<wit::ExitStatus> for ExitStatus {
    fn from(status: wit::ExitStatus) -> Self {
        match status {
            wit::ExitStatus::Exited(code) => ExitStatus::Exited(code),
            wit::ExitStatus::Killed => ExitStatus::Killed,
            wit::ExitStatus::TimedOut(ms) => ExitStatus::TimedOut(ms),
        }
    }
}

/// Reads as a few words for the user, such as `exit 101`, as
/// [`ToolResult::with_status`](crate::ToolResult::with_status) shows them.
///
/// ```
/// use aw::process::ExitStatus;
/// assert_eq!(ExitStatus::Exited(101).to_string(), "exit 101");
/// assert_eq!(ExitStatus::TimedOut(30_000).to_string(), "timed out after 30s");
/// ```
impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExitStatus::Exited(code) => write!(f, "exit {code}"),
            ExitStatus::Killed => f.write_str("killed"),
            ExitStatus::TimedOut(ms) if ms % 1000 == 0 => write!(f, "timed out after {}s", ms / 1000),
            ExitStatus::TimedOut(ms) => write!(f, "timed out after {ms}ms"),
        }
    }
}

impl From<wit::Error> for ProcessError {
    fn from(error: wit::Error) -> Self {
        match error {
            wit::Error::NotAllowed(message) => ProcessError::NotAllowed(message),
            wit::Error::SpawnFailed(message) => ProcessError::SpawnFailed(message),
        }
    }
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessError::NotAllowed(message) | ProcessError::SpawnFailed(message) => f.write_str(message),
            ProcessError::Closed => f.write_str("the program closed its input"),
        }
    }
}

impl std::error::Error for ProcessError {}

impl From<ProcessError> for crate::Error {
    fn from(error: ProcessError) -> Self {
        match error {
            ProcessError::NotAllowed(_) => crate::Error::Denied(error.to_string()),
            ProcessError::SpawnFailed(_) | ProcessError::Closed => crate::Error::Backend(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_names_the_environment_and_never_prints_its_values() {
        let command = Command::new("gh")
            .args(["issue", "list"])
            .cwd("/work")
            .env("GH_TOKEN", "ghp_secret")
            .env("LANG", "C.UTF-8");
        for shown in [format!("{command:?}"), format!("{command:#?}")] {
            assert!(!shown.contains("ghp_secret") && !shown.contains("C.UTF-8"), "{shown}");
            for kept in ["gh", "issue", "list", "/work", "GH_TOKEN=<redacted>", "LANG=<redacted>"] {
                assert!(shown.contains(kept), "{shown}");
            }
        }
    }
}
