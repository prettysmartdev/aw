//! `aw:host/process`: the programs a hook is granted, started with separate
//! arguments, no shell, the environment its grants name, and killed with the
//! hook.
//!
//! Each program leads a process group of its own, which the processes it
//! starts belong to, and is killed with all of it. A program that ended by
//! itself leaves the rest of its group running: its output ends for the hook
//! with what was written by then, and what the others still write is read
//! and thrown away, so that they do not fail on a closed pipe.

use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use aw_data::{LogLevel, Preopen, ProcessEnv, ResolvedHook};
use futures::future::{BoxFuture, Fuse, FutureExt};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, watch};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Access, Accessor, Destination, HasSelf, Resource, Source, StreamConsumer, StreamProducer, StreamReader,
    StreamResult, VecBuffer,
};

use crate::bindings::process::{self, Command, Error, ExitStatus};
use crate::error::{Denial, DeniedCapability, HookRef};
use crate::events::EventSender;
use crate::host::log::HOST;
use crate::host::rate::{Admit, Burst};
use crate::host::{LogRecord, LogSink};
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
    /// Where a process without a working directory runs: the host
    /// directory of the hook's first `fs` grant; none without one.
    default_cwd: Option<PathBuf>,
    /// How long `wait` waits before it kills the child.
    deadline: Duration,
    /// How many children the hook has running.
    live: Arc<AtomicUsize>,
}

/// How many denied process starts of one instance are shown to the user
/// in each [`DENIAL_WINDOW`]. A hook that keeps starting what it was not
/// granted is told so every time; the user and the log are told only of
/// these, and once that the rest are left out.
pub(crate) const DENIAL_BURST: u32 = 5;

/// The window [`DENIAL_BURST`] is counted in.
pub(crate) const DENIAL_WINDOW: Duration = Duration::from_secs(60);

/// The limiter of one instance's denied process starts.
pub(crate) const fn process_denials() -> Burst {
    Burst::new(DENIAL_BURST, DENIAL_WINDOW)
}

/// Tells the user that `hook` was denied `capability` when starting a
/// process, while its denials fit `burst` at `now`. The first one that
/// does not fit is logged, once for its window; the rest cost a counter.
fn report_denial(
    burst: &mut Burst,
    events: &EventSender,
    log: &LogSink,
    hook: &HookRef,
    capability: DeniedCapability,
    now: Instant,
) {
    match burst.admit(now) {
        Admit::Pass { .. } => {
            let _ = events.send(SessionEvent::Denied(Denial {
                hook: hook.clone(),
                capability,
            }));
        }
        Admit::Hold { first: true } => {
            let mut record = LogRecord::new(
                LogLevel::Warn,
                HOST,
                format!(
                    "hook `{}` was denied starting a process more than {DENIAL_BURST} times in a minute; its further denials are not shown until it stops",
                    hook.name
                ),
            );
            record.fields.insert("hook".to_string(), hook.name.clone().into());
            log.write(record);
        }
        Admit::Hold { first: false } => {}
    }
}

/// The most children one hook may have running at once.
const MAX_LIVE_CHILDREN: usize = 64;

/// One running child in a hook's count, until dropped.
struct Live(Arc<AtomicUsize>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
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
            path: host.var(aw_data::vars::PATH).map(str::to_string),
            env: hook
                .grants
                .env
                .iter()
                .filter_map(|name| Some((name.clone(), host.var(name)?.to_string())))
                .collect(),
            dirs: hook.grants.fs.clone(),
            default_cwd: hook.grants.fs.first().map(|preopen| preopen.host.clone()),
            deadline: Duration::from_millis(hook.limits.call_timeout_ms),
            live: Arc::default(),
        }
    }

    /// Counts one more running child, unless the hook has too many.
    fn admit(&self) -> Result<Live, Refusal> {
        if self.live.fetch_add(1, Ordering::Relaxed) >= MAX_LIVE_CHILDREN {
            self.live.fetch_sub(1, Ordering::Relaxed);
            return Err(Refusal::spawn_failed(format!(
                "this hook already has {MAX_LIVE_CHILDREN} processes running, the most a hook may have; wait for some to end"
            )));
        }
        Ok(Live(self.live.clone()))
    }

    /// The process `command` asks for, if the grants allow it.
    fn command(&self, command: &Command) -> Result<tokio::process::Command, Refusal> {
        let program = self.program(&command.program)?;
        let cwd = self.cwd(&command.program, command.cwd.as_deref())?;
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
        #[cfg(unix)]
        process.process_group(0);
        Ok(process)
    }

    /// The file to run: an allowed program exactly as granted, an absolute
    /// path as it is and a name from the host's `PATH`.
    fn program(&self, program: &str) -> Result<PathBuf, Refusal> {
        if !self.allowed.iter().any(|allowed| allowed == program) {
            // The name is the hook's own text and is shown to the user.
            let program = shown(program);
            return Err(Refusal {
                error: Error::NotAllowed(format!("`{program}` is not on this hook's process allowlist")),
                denied: Some(DeniedCapability::Process { program }),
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
    /// a granted directory, symbolic links included. Without one, `program`
    /// runs in the hook's first granted directory; a hook granted none
    /// must not start it anywhere, least of all where aw started.
    fn cwd(&self, program: &str, cwd: Option<&str>) -> Result<PathBuf, Refusal> {
        let Some(cwd) = cwd else {
            return self.default_cwd.clone().ok_or_else(|| Refusal {
                error: Error::NotAllowed(format!(
                    "`{program}` has no working directory: name one inside a directory this hook is granted, and grant the hook one"
                )),
                denied: Some(DeniedCapability::ProcessDirectory {
                    program: shown(program),
                }),
            });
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
    /// program, or the programs it starts, load or run other code would run
    /// something other than the program granted, so a hook may not set
    /// them; see [`runs_other_code`].
    fn env(&self, overlay: &[(String, String)]) -> Result<Vec<(String, String)>, Refusal> {
        let mut env = self.env.clone();
        for (name, value) in overlay {
            if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
                return Err(Refusal::not_allowed(format!(
                    "`{name}` is not a valid environment variable"
                )));
            }
            if runs_other_code(name) {
                return Err(Refusal::not_allowed(format!(
                    "`{name}` can make the program load or run other code, so a hook may not set it"
                )));
            }
            env.retain(|(granted, _)| granted != name);
            env.push((name.clone(), value.clone()));
        }
        Ok(env)
    }
}

/// Variables a hook may not set for a process, matched without regard to
/// case: each makes a program load or run code other than the program
/// granted. Dynamic loaders, shells, interpreters and git read them; `PATH`
/// would decide which programs a granted program finds.
const RUNS_OTHER_CODE: &[&str] = &[
    "PATH",
    // Shells.
    "BASH_ENV",
    "ENV",
    "SHELLOPTS",
    "BASHOPTS",
    "PROMPT_COMMAND",
    "PS4",
    // Interpreters.
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PYTHONHOME",
    "PYTHONUSERBASE",
    "PERL5OPT",
    "PERL5LIB",
    "PERLLIB",
    "PERL5DB",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    // Programs that git and other tools start.
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_PROXY_COMMAND",
    "GIT_EXTERNAL_DIFF",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_TEMPLATE_DIR",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "MANPAGER",
    "LESSOPEN",
    "LESSCLOSE",
    "BROWSER",
    "GIT_DIR",
    "GIT_WORK_TREE",
    // Where programs look for their own startup and configuration files,
    // which name commands (`~/.gitconfig`, `~/.npmrc`, `~/.zshenv`).
    "HOME",
    "XDG_CONFIG_HOME",
    "ZDOTDIR",
    // Libraries, modules and plugins loaded at start.
    "GCONV_PATH",
    "OPENSSL_CONF",
    "OPENSSL_MODULES",
    "CLASSPATH",
    "PYTHONPYCACHEPREFIX",
    "GEM_HOME",
    "GEM_PATH",
    "BUNDLE_GEMFILE",
    "DOTNET_STARTUP_HOOKS",
    // Build tools: flags and programs they run.
    "GOFLAGS",
    "RUSTC",
    "CARGO_HOME",
    "CC",
    "CXX",
    "MAKEFLAGS",
    // Where the program's traffic goes and whose certificates it trusts.
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

/// Prefixes of variables a hook may not set: the dynamic loaders' (`LD_`,
/// `DYLD_`), git's configuration (`GIT_CONFIG`, `GIT_CONFIG_COUNT`,
/// `GIT_CONFIG_KEY_0`, …, which can name commands), npm's, and functions
/// exported to bash (`BASH_FUNC_name%%`). The list is best effort: a
/// program may read a variable this does not know.
const RUNS_OTHER_CODE_PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_CONFIG", "NPM_CONFIG_", "BASH_FUNC_"];

/// A program name as a hook gave it, fit to show: no control, escape or
/// invisible character acts on the terminal, and it is not longer than a
/// name needs to be.
fn shown(program: &str) -> String {
    const LONGEST: usize = 200;
    let mut name: String = program.chars().take(LONGEST).collect();
    if program.chars().count() > LONGEST {
        name.push('…');
    }
    aw_data::visible(&name)
}

/// Whether setting `name` can make a program load or run other code.
fn runs_other_code(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    RUNS_OTHER_CODE.contains(&name.as_str())
        || RUNS_OTHER_CODE_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        // Cargo runs `CARGO_TARGET_<TRIPLE>_RUNNER` and `_LINKER`.
        || (name.starts_with("CARGO_TARGET_") && (name.ends_with("_RUNNER") || name.ends_with("_LINKER")))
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

/// A child process and the process group it leads.
struct Group(Mutex<tokio::process::Child>);

impl Group {
    fn child(&self) -> MutexGuard<'_, tokio::process::Child> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Kills the child and every process in its group, unless the child
    /// has been waited for: until then its id is its own, after that the
    /// system may give it to another process.
    fn kill(&self) {
        let mut child = self.child();
        #[cfg(unix)]
        if let Some(leader) = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL);
        }
        let _ = child.start_kill();
    }

    /// Waits until the child has ended, whatever else is in its group, and
    /// returns its exit code; none when a signal ended it.
    async fn wait(&self) -> Option<i32> {
        // The child is locked only while it is polled, so `kill` never
        // waits for it to end.
        let ended = std::future::poll_fn(|cx| {
            let mut child = self.child();
            std::pin::pin!(child.wait()).poll(cx)
        });
        ended.await.ok().and_then(|status| status.code())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The programs the hooks of one session started and that still run.
#[derive(Default)]
pub(crate) struct Processes(Arc<Mutex<Running>>);

#[derive(Default)]
struct Running {
    /// The session is over: nothing it started may run on.
    ended: bool,
    groups: Vec<Weak<Group>>,
}

impl Processes {
    fn track(&self, group: &Arc<Group>) {
        let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if running.ended {
            group.kill();
        } else {
            running.groups.retain(|group| group.strong_count() > 0);
            running.groups.push(Arc::downgrade(group));
        }
    }

    /// Kills every program still running when what it returns is dropped.
    /// The tasks that watch them do so too, but aw may exit before those
    /// run again.
    pub(crate) fn end_on_drop(&self) -> EndProcesses {
        EndProcesses(Arc::clone(&self.0))
    }
}

/// Kills a session's programs when dropped; see [`Processes::end_on_drop`].
pub(crate) struct EndProcesses(Arc<Mutex<Running>>);

impl Drop for EndProcesses {
    fn drop(&mut self) {
        let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        running.ended = true;
        for group in running.groups.drain(..).filter_map(|group| group.upgrade()) {
            group.kill();
        }
    }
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
    /// Watches `child` from a task that kills it and its group when asked
    /// or when the hook lets go of it. A child that ended first leaves its
    /// group running.
    fn watch(mut child: tokio::process::Child, deadline: Duration, live: Live, processes: &Processes) -> Self {
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (status_sender, status) = watch::channel(None);
        let (ending, mut endings) = mpsc::unbounded_channel();
        let group = Arc::new(Group(Mutex::new(child)));
        processes.track(&group);
        tokio::spawn(async move {
            // Counted until the child has ended.
            let _live = live;
            let status = tokio::select! {
                biased;
                exited = group.wait() => match exited {
                    Some(code) => ExitStatus::Exited(code),
                    None => ExitStatus::Killed,
                },
                ending = endings.recv() => {
                    group.kill();
                    group.wait().await;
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

    /// A way to kill the child that does not keep it alive.
    fn kill_handle(&self) -> KillHandle {
        KillHandle(self.ending.downgrade())
    }
}

/// Kills one child process and its group, for the host to end what a
/// cancelled call started. It does not hold the child: when the hook lets
/// go of the resource the child is killed as before, and the handle is gone.
pub(crate) struct KillHandle(mpsc::WeakUnboundedSender<Ending>);

impl KillHandle {
    /// Whether the child ended or the hook let go of it.
    pub(crate) fn is_gone(&self) -> bool {
        self.0.upgrade().is_none_or(|ending| ending.is_closed())
    }

    /// Kills the child. Returns whether it was still running.
    pub(crate) fn kill(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|ending| ending.send(Ending::Killed).is_ok())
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
        if ctx.calls.current().is_some_and(|group| group.cancelled()) {
            stdin.close(&mut store)?;
            return Ok(Err(Error::SpawnFailed("the tool call was cancelled".into())));
        }
        let started = ctx.process.command(&command).and_then(|mut process| {
            let live = ctx.process.admit()?;
            let child = process.spawn().map_err(|error| {
                Refusal::spawn_failed(format!("could not start `{}`: {error}", shown(&command.program)))
            })?;
            Ok((child, live))
        });
        let (mut child, live) = match started {
            Ok(started) => started,
            Err(refusal) => {
                if let Some(capability) = refusal.denied {
                    report_denial(
                        &mut ctx.spawn_denials,
                        &ctx.services.events,
                        &ctx.services.log,
                        &ctx.hook,
                        capability,
                        Instant::now(),
                    );
                }
                stdin.close(&mut store)?;
                return Ok(Err(refusal.error));
            }
        };
        let input = child.stdin.take();
        let child = Child::watch(child, ctx.process.deadline, live, &ctx.services.processes);
        // Under the call into the hook that runs now, so cancelling that
        // call can kill what it started and no other call's.
        ctx.calls.track_child(child.kill_handle());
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

    /// The deadline `wait` applies: the hook's `call_timeout_ms`.
    fn time_limit(&mut self, child: Resource<Child>) -> wasmtime::Result<u64> {
        self.table.get(&child)?;
        Ok(u64::try_from(self.process.deadline.as_millis()).unwrap_or(u64::MAX))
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
        let child = store.get().table.get_mut(&child)?;
        match child
            .stdout
            .take()
            .map(|stdout| PipeProducer::new(stdout, &child.status))
        {
            Some(stdout) => Ok(Some(StreamReader::new(&mut store, stdout)?)),
            None => Ok(None),
        }
    }

    fn take_stderr(
        mut store: Access<'_, T, Self>,
        child: Resource<Child>,
    ) -> wasmtime::Result<Option<StreamReader<u8>>> {
        let child = store.get().table.get_mut(&child)?;
        match child
            .stderr
            .take()
            .map(|stderr| PipeProducer::new(stderr, &child.status))
        {
            Some(stderr) => Ok(Some(StreamReader::new(&mut store, stderr)?)),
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

/// A child's output, read into the hook's stream as it arrives. It ends
/// when the pipe does, or once the child has ended and everything written
/// by then is read: processes the child left running may hold the pipe open
/// for as long as they like.
struct PipeProducer<R> {
    /// None once it was handed to [`discard`].
    pipe: Option<R>,
    /// Completes when the child has ended.
    ended: Fuse<BoxFuture<'static, ()>>,
    /// How many of the bytes that were in the pipe when the child had ended
    /// are still to be read.
    left: Option<u64>,
}

impl<R> PipeProducer<R> {
    fn new(pipe: R, status: &watch::Receiver<Option<ExitStatus>>) -> Self {
        let mut status = status.clone();
        let ended = async move {
            let _ = status.wait_for(Option::is_some).await;
        };
        Self {
            pipe: Some(pipe),
            ended: ended.boxed().fuse(),
            left: None,
        }
    }
}

/// A pipe whose unread bytes can be counted and read without waiting.
trait Buffered {
    /// How many bytes are in the pipe now; none if that cannot be told.
    fn buffered(&self) -> Option<u64>;

    /// Reads bytes that [`buffered`](Self::buffered) counted. It asks the
    /// system itself: tokio may not have been told of them yet.
    fn read_buffered(&self, buffer: &mut [u8]) -> usize;
}

#[cfg(unix)]
impl<R: std::os::fd::AsFd> Buffered for R {
    fn buffered(&self) -> Option<u64> {
        rustix::io::ioctl_fionread(self).ok()
    }

    fn read_buffered(&self, buffer: &mut [u8]) -> usize {
        rustix::io::retry_on_intr(|| rustix::io::read(self, &mut *buffer)).unwrap_or(0)
    }
}

#[cfg(not(unix))]
impl<R: AsyncRead> Buffered for R {
    fn buffered(&self) -> Option<u64> {
        None
    }

    fn read_buffered(&self, _buffer: &mut [u8]) -> usize {
        0
    }
}

/// Reads `pipe` to its end and throws away what comes, so that a process
/// its program left running can go on writing to it.
fn discard(mut pipe: impl AsyncRead + Send + Unpin + 'static) {
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
    });
}

impl<D, R> StreamProducer<D> for PipeProducer<R>
where
    R: AsyncRead + Buffered + Send + Unpin + 'static,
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
        let this = &mut *self;
        let Some(pipe) = &mut this.pipe else {
            return Poll::Ready(Ok(StreamResult::Dropped));
        };
        if this.ended.poll_unpin(cx).is_ready() {
            this.left = pipe.buffered();
        }
        let mut destination = destination.as_direct(store, CHUNK);
        if let Some(left) = &mut this.left {
            let buffer = destination.remaining()?;
            let most = usize::try_from(*left).unwrap_or(usize::MAX).min(buffer.len());
            let read = pipe.read_buffered(&mut buffer[..most]);
            if read == 0 {
                if let Some(pipe) = this.pipe.take() {
                    discard(pipe);
                }
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
            *left -= read as u64;
            destination.mark_written(read);
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut buffer = ReadBuf::new(destination.remaining()?);
        match Pin::new(pipe).poll_read(cx, &mut buffer) {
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
                added: false,
            }],
            default_cwd: Some(dir.join("work")),
            deadline: Duration::from_secs(1),
            live: Arc::default(),
        }
    }

    #[test]
    fn a_hook_hammering_denied_programs_is_reported_a_few_times_then_once() {
        let dir = tempfile::tempdir().unwrap();
        let (events, mut shown) = crate::events::channel();
        let log = LogSink::new(
            dir.path().join("log.jsonl"),
            "s".into(),
            LogLevel::Info,
            LogLevel::Warn,
            events.clone(),
        );
        let hook = HookRef {
            name: "tools".into(),
            location: None,
        };
        let denied = || DeniedCapability::Process { program: "rm".into() };
        let mut burst = process_denials();
        let start = Instant::now();
        for _ in 0..10_000 {
            report_denial(&mut burst, &events, &log, &hook, denied(), start);
        }
        let mut denials = 0;
        let mut warnings = Vec::new();
        while let Ok(event) = shown.try_recv() {
            match event {
                SessionEvent::Denied(_) => denials += 1,
                SessionEvent::Log(record) => warnings.push(record.message),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(denials, DENIAL_BURST as usize);
        assert_eq!(
            warnings,
            [
                "hook `tools` was denied starting a process more than 5 times in a minute; its further denials are not shown until it stops"
            ]
        );
        let file = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(file.lines().count(), 1, "the log has the one warning");

        // After a quiet minute a denial is shown again.
        report_denial(&mut burst, &events, &log, &hook, denied(), start + DENIAL_WINDOW);
        assert!(matches!(shown.try_recv(), Ok(SessionEvent::Denied(_))));
        assert!(shown.try_recv().is_err());
    }

    /// A `sleep` the host watches as it watches a hook's child.
    fn sleeper() -> (Child, u32) {
        let mut command = tokio::process::Command::new("sleep");
        command
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        (
            Child::watch(
                child,
                Duration::from_secs(60),
                Live(Arc::new(AtomicUsize::new(1))),
                &Processes::default(),
            ),
            pid,
        )
    }

    /// A process starts even while its session ends: it is killed at once.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_end_of_a_session_kills_what_runs_and_what_starts_later() {
        let processes = Processes::default();
        let start = || {
            let child = tokio::process::Command::new("sleep").arg("30").spawn().unwrap();
            let live = Live(Arc::new(AtomicUsize::new(1)));
            Child::watch(child, Duration::from_secs(60), live, &processes)
        };
        let before = start();
        let end = processes.end_on_drop();
        assert!(before.status.borrow().is_none());
        drop(end);
        assert_eq!(ended(&before).await, ExitStatus::Killed);
        assert_eq!(ended(&start()).await, ExitStatus::Killed);
    }

    async fn ended(child: &Child) -> ExitStatus {
        let mut status = child.status.clone();
        let waited = tokio::time::timeout(Duration::from_secs(1), status.wait_for(Option::is_some)).await;
        waited.expect("the child is dead within a second").unwrap().unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_kill_handle_kills_its_child_and_no_other() {
        let (child, _) = sleeper();
        let (other, _) = sleeper();
        let handle = child.kill_handle();
        assert!(!handle.is_gone());
        assert!(handle.kill(), "it was running");
        assert_eq!(ended(&child).await, ExitStatus::Killed);
        assert!(other.status.borrow().is_none(), "another child is untouched");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(handle.is_gone(), "nothing is left to kill");
        assert!(!handle.kill());
        assert!(other.status.borrow().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_kill_handle_does_not_keep_a_child_the_hook_let_go_of() {
        let (child, pid) = sleeper();
        let handle = child.kill_handle();
        let mut status = child.status.clone();
        // The hook drops the resource: the child is killed as it always
        // was, though the handle is still held.
        drop(child);
        let waited = tokio::time::timeout(Duration::from_secs(1), status.wait_for(Option::is_some)).await;
        assert_eq!(
            *waited.expect("killed with the resource").unwrap(),
            Some(ExitStatus::Killed)
        );
        assert!(handle.is_gone());
        assert!(!handle.kill());
        assert!(!Path::new("/proc").join(pid.to_string()).exists() || !cfg!(target_os = "linux"));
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
        assert_eq!(policy.cwd("tool", Some("/work")).unwrap(), work);
        assert_eq!(policy.cwd("tool", Some("/work/./src/")).unwrap(), work.join("src"));
        for outside in ["/work/../etc", "/etc", "work", "/workshop"] {
            let refusal = policy.cwd("tool", Some(outside)).unwrap_err();
            assert!(matches!(refusal.error, Error::NotAllowed(_)), "{outside}");
            assert_eq!(refusal.denied, None, "{outside}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/", dir.path().join("work/escape")).unwrap();
            assert!(matches!(
                policy.cwd("tool", Some("/work/escape")).unwrap_err().error,
                Error::NotAllowed(_)
            ));
        }
    }

    #[test]
    fn without_a_working_directory_a_process_runs_in_the_first_granted_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = policy(dir.path());
        assert_eq!(policy.cwd("tool", None).unwrap(), dir.path().join("work"));
        policy.dirs.clear();
        policy.default_cwd = None;
        let refusal = policy.cwd("tool", None).unwrap_err();
        let Error::NotAllowed(message) = &refusal.error else {
            panic!("{:?}", refusal.error);
        };
        assert!(message.contains("no working directory"), "{message}");
        assert_eq!(
            refusal.denied,
            Some(DeniedCapability::ProcessDirectory { program: "tool".into() })
        );
    }

    #[test]
    fn a_new_process_runs_in_the_hooks_first_granted_directory() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        std::fs::create_dir_all(&first).unwrap();
        let mut hook = aw_data::ResolvedHook {
            name: "tools".into(),
            declared_kinds: Vec::new(),
            kinds: Vec::new(),
            stack: aw_data::StackName::main(),
            source: aw_data::manifest::SourceRef::path("tools.wasm", Path::new("/")),
            sha256: None,
            uses: Default::default(),
            config: Default::default(),
            grants: Default::default(),
            limits: Default::default(),
            origin: aw_data::HookOrigin::Default,
            replaces: false,
            written: Default::default(),
            settings: Default::default(),
        };
        hook.grants.fs = vec![
            Preopen {
                host: first.clone(),
                guest: "/first".into(),
                mode: FsMode::ReadOnly,
                added: false,
            },
            Preopen {
                host: dir.path().to_path_buf(),
                guest: "/second".into(),
                mode: FsMode::ReadWrite,
                added: false,
            },
        ];
        let host = ProcessEnv::new("/where/aw/started");
        assert_eq!(ProcessPolicy::new(&hook, &host).cwd("git", None).unwrap(), first);
        hook.grants.fs.clear();
        assert!(ProcessPolicy::new(&hook, &host).cwd("git", None).is_err());
    }

    #[test]
    fn a_hook_runs_only_so_many_children_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy(dir.path());
        let running: Vec<Live> = (0..MAX_LIVE_CHILDREN).map(|_| policy.admit().unwrap()).collect();
        let Err(refusal) = policy.admit() else {
            panic!("one too many was admitted");
        };
        assert!(matches!(&refusal.error, Error::SpawnFailed(message) if message.contains("64 processes")));
        // One ends: another may start.
        drop(running);
        assert!(policy.admit().is_ok());
    }

    #[test]
    fn a_denied_program_is_named_without_its_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let refusal = policy(dir.path()).program("x\u{1b}]52;c;aGk=\u{7}").unwrap_err();
        let Error::NotAllowed(message) = &refusal.error else {
            panic!("not refused");
        };
        assert!(message.starts_with("`x\\u{1b}]52;c;aGk=\\u{7}`"), "{message}");
        assert!(shown(&"a".repeat(500)).chars().count() == 201);
    }

    #[test]
    fn the_environment_is_the_grants_and_the_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let policy = policy(dir.path());
        let overlay = [("LANG".to_string(), "C".to_string()), ("TOKEN".into(), "x".into())];
        assert_eq!(
            policy.env(&overlay).unwrap(),
            [
                ("HOME".to_string(), "/home/me".to_string()),
                ("LANG".into(), "C".into()),
                ("TOKEN".into(), "x".into())
            ]
        );
        for name in [
            "HOME",
            "XDG_CONFIG_HOME",
            "ZDOTDIR",
            "BASH_FUNC_ls%%",
            "GIT_DIR",
            "OPENSSL_CONF",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
            "https_proxy",
            "SSL_CERT_FILE",
            "LESSOPEN",
            "CC",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "BASH_ENV",
            "ENV",
            "NODE_OPTIONS",
            "node_options",
            "PYTHONSTARTUP",
            "PYTHONPATH",
            "PERL5OPT",
            "RUBYOPT",
            "GIT_SSH_COMMAND",
            "GIT_EXEC_PATH",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "PROMPT_COMMAND",
            "PATH",
            "A=B",
            "",
        ] {
            let overlay = [(name.to_string(), "x".to_string())];
            assert!(
                matches!(policy.env(&overlay).unwrap_err().error, Error::NotAllowed(_)),
                "{name}"
            );
        }
        let Error::NotAllowed(message) = policy.env(&[("BASH_ENV".into(), "/x".into())]).unwrap_err().error else {
            panic!("not refused");
        };
        assert!(message.contains("load or run other code"), "{message}");
        assert!(policy.env(&[("GITHUB_TOKEN".into(), "x".into())]).is_ok());
    }
}
