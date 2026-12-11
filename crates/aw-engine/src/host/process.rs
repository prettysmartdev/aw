//! `aw:host/process`: the programs a hook is granted, started with separate
//! arguments, no shell, the environment its grants name, and killed with the
//! hook.

use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};
use std::time::Duration;

use aw_data::{Preopen, ProcessEnv, ResolvedHook};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, watch};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Access, Accessor, Destination, HasSelf, Resource, Source, StreamConsumer, StreamProducer, StreamReader,
    StreamResult, VecBuffer,
};

use crate::bindings::process::{self, Command, Error, ExitStatus};
use crate::error::{Denial, DeniedCapability};
use crate::sandbox::HookCtx;
use crate::session::SessionEvent;

/// How many bytes one read of a child's output asks for.
const CHUNK: usize = 8192;

/// What one hook may start, from its grants.
#[derive(Debug, Clone)]
pub(crate) struct ProcessPolicy {
    /// The programs granted, as written in the manifest.
    allowed: Vec<String>,
    /// The host's `PATH`, where granted names are looked up. The hook's own
    /// variables never take part, so it cannot point a name elsewhere.
    path: Option<String>,
    /// The granted variables and their values.
    env: Vec<(String, String)>,
    /// The granted directories, where working directories may be.
    dirs: Vec<Preopen>,
    /// Where a process without a working directory runs: where aw started.
    default_cwd: PathBuf,
    /// How long `wait` waits before it kills the child.
    deadline: Duration,
}

/// Why a command was not started.
#[derive(Debug)]
pub(crate) struct Refusal {
    /// What the hook is told.
    error: Error,
    /// What the user is told, when the manifest could allow it.
    denied: Option<DeniedCapability>,
}

impl Refusal {
    fn not_allowed(message: String) -> Self {
        Self {
            error: Error::NotAllowed(message),
            denied: None,
        }
    }

    fn spawn_failed(message: String) -> Self {
        Self {
            error: Error::SpawnFailed(message),
            denied: None,
        }
    }
}

impl ProcessPolicy {
    /// The policy of `hook` in `host`.
    pub(crate) fn new(hook: &ResolvedHook, host: &ProcessEnv) -> Self {
        Self {
            allowed: hook.grants.process.clone(),
            path: host.var("PATH").map(str::to_string),
            env: hook
                .grants
                .env
                .iter()
                .filter_map(|name| Some((name.clone(), host.var(name)?.to_string())))
                .collect(),
            dirs: hook.grants.fs.clone(),
            default_cwd: host.cwd().to_path_buf(),
            deadline: Duration::from_millis(hook.limits.call_timeout_ms),
        }
    }

    /// The process `command` asks for, if the grants allow it.
    fn command(&self, command: &Command) -> Result<tokio::process::Command, Refusal> {
        let program = self.program(&command.program)?;
        let cwd = self.cwd(command.cwd.as_deref())?;
        let env = self.env(&command.env)?;
        let mut process = tokio::process::Command::new(program);
        process
            .args(&command.args)
            .current_dir(cwd)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(process)
    }

    /// The file to run: an allowed program exactly as granted, an absolute
    /// path as it is and a name from the host's `PATH`.
    fn program(&self, program: &str) -> Result<PathBuf, Refusal> {
        if !self.allowed.iter().any(|allowed| allowed == program) {
            return Err(Refusal {
                error: Error::NotAllowed(format!("`{program}` is not on this hook's process allowlist")),
                denied: Some(DeniedCapability::Process {
                    program: program.to_string(),
                }),
            });
        }
        if program.starts_with('/') {
            return Ok(PathBuf::from(program));
        }
        self.path
            .iter()
            .flat_map(std::env::split_paths)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(program))
            .find(|candidate| is_executable(candidate))
            .ok_or_else(|| Refusal::spawn_failed(format!("`{program}` was not found on PATH")))
    }

    /// The host directory for the guest path `cwd`, which must stay inside
    /// a granted directory, symbolic links included.
    fn cwd(&self, cwd: Option<&str>) -> Result<PathBuf, Refusal> {
        let Some(cwd) = cwd else {
            return Ok(self.default_cwd.clone());
        };
        let outside = || {
            Refusal::not_allowed(format!(
                "the working directory {cwd} is not in a directory this hook is granted"
            ))
        };
        let guest = normalize(cwd).ok_or_else(outside)?;
        for dir in &self.dirs {
            let Ok(rest) = guest.strip_prefix(&dir.guest) else {
                continue;
            };
            let missing = |error: std::io::Error| Refusal::spawn_failed(format!("working directory {cwd}: {error}"));
            let host = dir.host.join(rest).canonicalize().map_err(missing)?;
            let root = dir.host.canonicalize().map_err(missing)?;
            return if host.starts_with(&root) {
                Ok(host)
            } else {
                Err(outside())
            };
        }
        Err(outside())
    }

    /// The granted variables with `overlay` on top. Variables that make the
    /// dynamic loader load code would run something other than the program
    /// granted, so they are refused.
    fn env(&self, overlay: &[(String, String)]) -> Result<Vec<(String, String)>, Refusal> {
        let mut env = self.env.clone();
        for (name, value) in overlay {
            if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
                return Err(Refusal::not_allowed(format!(
                    "`{name}` is not a valid environment variable"
                )));
            }
            if name.starts_with("LD_") || name.starts_with("DYLD_") {
                return Err(Refusal::not_allowed(format!(
                    "`{name}` makes the dynamic loader load code, so a hook may not set it"
                )));
            }
            env.retain(|(granted, _)| granted != name);
            env.push((name.clone(), value.clone()));
        }
        Ok(env)
    }
}

/// `path` with `.` removed and `..` applied, if it is absolute.
fn normalize(path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return None;
    }
    let mut normal = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::Normal(name) => normal.push(name),
            Component::ParentDir => {
                normal.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    Some(normal)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Why a child is being ended.
#[derive(Debug, Clone, Copy)]
enum Ending {
    Killed,
    TimedOut,
}

/// A running child, as a hook holds it.
pub struct Child {
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    status: watch::Receiver<Option<ExitStatus>>,
    /// Ends the child. Dropping the last sender, as dropping the resource
    /// does, kills it too.
    ending: mpsc::UnboundedSender<Ending>,
}

impl Child {
    /// Watches `child` from a task that kills it when asked or when the
    /// hook lets go of it.
    fn watch(mut child: tokio::process::Child, deadline: Duration) -> Self {
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (status_sender, status) = watch::channel(None);
        let (ending, mut endings) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let status = tokio::select! {
                exited = child.wait() => match exited.ok().and_then(|status| status.code()) {
                    Some(code) => ExitStatus::Exited(code),
                    None => ExitStatus::Killed,
                },
                ending = endings.recv() => {
                    let _ = child.kill().await;
                    match ending {
                        Some(Ending::TimedOut) => {
                            ExitStatus::TimedOut(u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX))
                        }
                        Some(Ending::Killed) | None => ExitStatus::Killed,
                    }
                }
            };
            let _ = status_sender.send(Some(status));
        });
        Self {
            stdout,
            stderr,
            status,
            ending,
        }
    }
}

impl process::Host for HookCtx {}

impl<T> process::HostWithStore<T> for HasSelf<HookCtx> {
    fn spawn(
        mut store: Access<'_, T, Self>,
        command: Command,
        mut stdin: StreamReader<u8>,
    ) -> wasmtime::Result<Result<Resource<Child>, Error>> {
        let ctx = store.get();
        let started = ctx.process.command(&command).and_then(|mut process| {
            process
                .spawn()
                .map_err(|error| Refusal::spawn_failed(format!("could not start `{}`: {error}", command.program)))
        });
        let mut child = match started {
            Ok(child) => child,
            Err(refusal) => {
                if let Some(capability) = refusal.denied {
                    let _ = ctx.services.events.send(SessionEvent::Denied(Denial {
                        hook: ctx.hook.clone(),
                        capability,
                    }));
                }
                stdin.close(&mut store)?;
                return Ok(Err(refusal.error));
            }
        };
        let input = child.stdin.take();
        let child = Child::watch(child, ctx.process.deadline);
        let child = ctx.table.push(child)?;
        match input {
            Some(input) => stdin.pipe(&mut store, PipeConsumer(input))?,
            None => stdin.close(&mut store)?,
        }
        Ok(Ok(child))
    }
}

impl process::HostChild for HookCtx {
    fn kill(&mut self, child: Resource<Child>) -> wasmtime::Result<()> {
        let _ = self.table.get(&child)?.ending.send(Ending::Killed);
        Ok(())
    }

    fn drop(&mut self, child: Resource<Child>) -> wasmtime::Result<()> {
        self.table.delete(child)?;
        Ok(())
    }
}

impl<T> process::HostChildWithStore<T> for HasSelf<HookCtx> {
    fn take_stdout(
        mut store: Access<'_, T, Self>,
        child: Resource<Child>,
    ) -> wasmtime::Result<Option<StreamReader<u8>>> {
        match store.get().table.get_mut(&child)?.stdout.take() {
            Some(stdout) => Ok(Some(StreamReader::new(&mut store, PipeProducer(stdout))?)),
            None => Ok(None),
        }
    }

    fn take_stderr(
        mut store: Access<'_, T, Self>,
        child: Resource<Child>,
    ) -> wasmtime::Result<Option<StreamReader<u8>>> {
        match store.get().table.get_mut(&child)?.stderr.take() {
            Some(stderr) => Ok(Some(StreamReader::new(&mut store, PipeProducer(stderr))?)),
            None => Ok(None),
        }
    }

    async fn wait(accessor: &Accessor<T, Self>, child: Resource<Child>) -> wasmtime::Result<ExitStatus> {
        let (mut status, ending, deadline) = accessor.with(|mut access| {
            let ctx = access.get();
            let child = ctx.table.get(&child)?;
            Ok::<_, wasmtime::Error>((child.status.clone(), child.ending.clone(), ctx.process.deadline))
        })?;
        if tokio::time::timeout(deadline, status.wait_for(Option::is_some))
            .await
            .is_err()
        {
            let _ = ending.send(Ending::TimedOut);
        }
        let ended = *status.wait_for(Option::is_some).await?;
        Ok(ended.unwrap_or(ExitStatus::Killed))
    }
}

/// A child's output, read into the hook's stream as it arrives.
struct PipeProducer<R>(R);

impl<D, R> StreamProducer<D> for PipeProducer<R>
where
    R: AsyncRead + Send + Unpin + 'static,
{
    type Item = u8;
    type Buffer = VecBuffer<u8>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        destination: Destination<'a, u8, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        // A zero-length read asks whether output is ready, which `AsyncRead`
        // cannot tell without reading: say yes and read on the next call.
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut destination = destination.as_direct(store, CHUNK);
        let mut buffer = ReadBuf::new(destination.remaining()?);
        match Pin::new(&mut self.0).poll_read(cx, &mut buffer) {
            Poll::Ready(Ok(())) if buffer.filled().is_empty() => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Ready(Ok(())) => {
                let read = buffer.filled().len();
                destination.mark_written(read);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The hook's stream, written to a child's input. The input closes when the
/// hook drops its end.
struct PipeConsumer(ChildStdin);

impl<D> StreamConsumer<D> for PipeConsumer {
    type Item = u8;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<D>,
        source: Source<'_, u8>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut source = source.as_direct(store);
        let written = match Pin::new(&mut self.0).poll_write(cx, source.remaining()?) {
            Poll::Ready(Ok(0)) if !source.remaining()?.is_empty() => return Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Ready(Ok(written)) => written,
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => return Poll::Pending,
        };
        source.mark_read(written);
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aw_data::manifest::FsMode;

    fn policy(dir: &Path) -> ProcessPolicy {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["tool", "sh"] {
            let path = bin.join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        std::fs::create_dir_all(dir.join("work/src")).unwrap();
        ProcessPolicy {
            allowed: vec!["tool".into(), "/usr/bin/env".into()],
            path: Some(format!("relative:{}", bin.display())),
            env: vec![("HOME".into(), "/home/me".into())],
            dirs: vec![Preopen {
                host: dir.join("work"),
                guest: "/work".into(),
                mode: FsMode::ReadOnly,
            }],
            default_cwd: "/started-here".into(),
            deadline: Duration::from_secs(1),
        }
    }

    #[test]
    fn only_programs_named_exactly_as_granted_run() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy(dir.path());
        assert_eq!(policy.program("tool").unwrap(), dir.path().join("bin/tool"));
        assert_eq!(policy.program("/usr/bin/env").unwrap(), PathBuf::from("/usr/bin/env"));
        let bin = dir.path().join("bin/tool").display().to_string();
        for refused in [
            "sh",
            "./tool",
            "../bin/tool",
            bin.as_str(),
            "tool ",
            "tool; sh",
            "sh -c tool",
            "env",
            "/usr/bin/../bin/env",
        ] {
            let refusal = policy.program(refused).unwrap_err();
            assert!(matches!(refusal.error, Error::NotAllowed(_)), "{refused}");
            assert_eq!(
                refusal.denied,
                Some(DeniedCapability::Process {
                    program: refused.to_string()
                })
            );
        }
    }

    #[test]
    fn granted_names_are_looked_up_on_the_hosts_absolute_path_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = policy(dir.path());
        policy.allowed.push("missing".into());
        assert!(matches!(
            policy.program("missing").unwrap_err().error,
            Error::SpawnFailed(_)
        ));
        policy.path = Some("relative".into());
        assert!(matches!(
            policy.program("tool").unwrap_err().error,
            Error::SpawnFailed(_)
        ));
    }

    #[test]
    fn working_directories_stay_in_granted_directories() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy(dir.path());
        let work = dir.path().join("work").canonicalize().unwrap();
        assert_eq!(policy.cwd(None).unwrap(), PathBuf::from("/started-here"));
        assert_eq!(policy.cwd(Some("/work")).unwrap(), work);
        assert_eq!(policy.cwd(Some("/work/./src/")).unwrap(), work.join("src"));
        for outside in ["/work/../etc", "/etc", "work", "/workshop"] {
            assert!(
                matches!(policy.cwd(Some(outside)).unwrap_err().error, Error::NotAllowed(_)),
                "{outside}"
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/", dir.path().join("work/escape")).unwrap();
            assert!(matches!(
                policy.cwd(Some("/work/escape")).unwrap_err().error,
                Error::NotAllowed(_)
            ));
        }
    }

    #[test]
    fn the_environment_is_the_grants_and_the_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy(dir.path());
        let overlay = [("HOME".to_string(), "/tmp".to_string()), ("TOKEN".into(), "x".into())];
        assert_eq!(
            policy.env(&overlay).unwrap(),
            [("HOME".to_string(), "/tmp".to_string()), ("TOKEN".into(), "x".into())]
        );
        for name in ["LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "A=B", ""] {
            let overlay = [(name.to_string(), "x".to_string())];
            assert!(
                matches!(policy.env(&overlay).unwrap_err().error, Error::NotAllowed(_)),
                "{name}"
            );
        }
    }
}
