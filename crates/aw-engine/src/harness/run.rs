//! [`Harness`]: one hook, run in-process against scripted neighbours.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::hooks::{
    CheckRequest, CommandSpec, Decision, Event, Message, ModelEvent, ModelInfo, Outcome, Question, Request, ToolCall,
    ToolResult, ToolSpec,
};
use crate::{
    CommandError, CommandInfo, ComponentInfo, ComponentStore, HookCall, HookFailure, LiveHook, LiveHooks, LockPolicy,
    Runtime, Session, SessionEvent, StatusLine,
};
use aw_data::{
    AwHome, Defaults, FileAction, HookKind, Lockfile, Manifest, PathOverrides, ProcessEnv, ResolvedManifest,
    SourceFile, StackName,
};
use serde::Serialize;
use tempfile::TempDir;

use super::ends::{ModelSource, Neighbours, Record, Script, ScriptedTool, json, steady};
use super::error::HarnessError;
use super::terminal::ScriptedTerminal;
use super::transcript::Transcript;

/// The name the hook under test has in its manifest.
const HOOK: &str = "hook";

/// A hook to test, and the neighbours it will have.
///
/// ```no_run
/// # async fn demo() -> Result<(), aw_engine::harness::HarnessError> {
/// use aw_engine::hooks::Request;
/// use aw_engine::harness::{Harness, Transcript};
///
/// let mut hook = Harness::load("target/wasm32-wasip3/release/my_retry.wasm")?
///     .with_model(Transcript::from_replies(["Hello!"]))
///     .start()
///     .await?;
/// hook.complete(Request { system: vec![], messages: vec![], tools: vec![], params: vec![], meta: vec![] }).await;
/// println!("{}", hook.record());
/// # Ok(())
/// # }
/// ```
pub struct Harness {
    info: ComponentInfo,
    kind: Option<HookKind>,
    config: toml::Table,
    permissions: toml::Table,
    limits: toml::Table,
    model: ModelSource,
    tools: Vec<ScriptedTool>,
    input: VecDeque<String>,
    terminal: Option<ScriptedTerminal>,
    vars: Vec<(String, String)>,
    work_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    conversation: Vec<Message>,
}

/// A started hook. Each call records itself, every neighbour call it made,
/// and the conversation and the hook's status lines when they changed, into
/// the [`record`](Running::record).
pub struct Running {
    kinds: Vec<HookKind>,
    path: PathBuf,
    hook: LiveHook,
    live: LiveHooks,
    neighbours: Arc<Neighbours>,
    record: Arc<Record>,
    terminal: Option<ScriptedTerminal>,
    conversation: Vec<Message>,
    status: Vec<StatusLine>,
    _temp: TempDir,
}

/// The model stack of a manifest, started so a test can record what it
/// answers with [`Harness::with_live_model`].
pub struct LiveModel {
    head: LiveHook,
    live: LiveHooks,
    _temp: TempDir,
}

impl Harness {
    /// Reads the component at `component`.
    pub fn load(component: impl AsRef<Path>) -> Result<Self, HarnessError> {
        Ok(Self {
            info: ComponentInfo::read(component.as_ref())?,
            kind: None,
            config: toml::Table::new(),
            permissions: toml::Table::new(),
            limits: toml::Table::new(),
            model: ModelSource::Transcript(VecDeque::new()),
            tools: Vec::new(),
            input: VecDeque::new(),
            terminal: None,
            vars: Vec::new(),
            work_dir: None,
            cache_dir: None,
            conversation: Vec::new(),
        })
    }

    /// What the component is.
    pub fn info(&self) -> &ComponentInfo {
        &self.info
    }

    /// Narrows the hook to `kind`, as a manifest's `kind` does; by default
    /// it joins every kind its component exports.
    pub fn kind(mut self, kind: HookKind) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Answers the hook's model calls from `transcript`.
    pub fn with_model(mut self, transcript: Transcript) -> Self {
        self.model = ModelSource::Transcript(transcript.completions.into());
        self
    }

    /// Answers the hook's model calls with a live model stack, recording
    /// its answers; see [`Running::transcript`].
    pub fn with_live_model(mut self, model: &LiveModel) -> Self {
        self.model = ModelSource::Live(model.head.clone());
        self
    }

    /// Gives the hook `config`, as its manifest entry's `config` table.
    pub fn with_config(mut self, config: toml::Table) -> Self {
        self.config = config;
        self
    }

    /// Grants the hook `permissions`, as its manifest entry's `permissions`
    /// table. `{cwd}` is the working directory.
    pub fn with_permissions(mut self, permissions: toml::Table) -> Self {
        self.permissions = permissions;
        self
    }

    /// Limits the hook, as its manifest entry's `limits` table.
    pub fn with_limits(mut self, limits: toml::Table) -> Self {
        self.limits = limits;
        self
    }

    /// Offers a tool from the tools stack that answers every call with
    /// `result`.
    pub fn with_tool(mut self, spec: ToolSpec, result: impl Into<String>) -> Self {
        self.tools.push(ScriptedTool {
            spec,
            result: result.into(),
        });
        self
    }

    /// Answers the hook's input calls with `lines`, then with no more input.
    pub fn with_input<S: Into<String>>(mut self, lines: impl IntoIterator<Item = S>) -> Self {
        self.input = lines.into_iter().map(Into::into).collect();
        self
    }

    /// Gives the hook `terminal` through `aw:host/terminal`.
    pub fn with_terminal(mut self, terminal: ScriptedTerminal) -> Self {
        self.terminal = Some(terminal);
        self
    }

    /// Starts the session's conversation with `messages`.
    pub fn with_conversation(mut self, messages: Vec<Message>) -> Self {
        self.conversation = messages;
        self
    }

    /// Sets an environment variable, for config secrets and `env` grants.
    pub fn with_var(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.vars.push((name.into(), value.into()));
        self
    }

    /// Runs the hook in `dir`, the `{cwd}` of its grants; by default an
    /// empty temporary directory.
    pub fn work_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.work_dir = Some(dir.into());
        self
    }

    /// Caches compiled code in `dir`; by default a temporary directory.
    pub fn cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cache_dir = Some(dir.into());
        self
    }

    /// Checks that the component exports a hook, and the kind picked.
    fn check_kind(&self) -> Result<(), HarnessError> {
        let path = || self.info.path.clone();
        let exported: Vec<HookKind> = self.info.hooks.iter().map(|hook| hook.kind).collect();
        match self.kind {
            Some(kind) if !exported.contains(&kind) => Err(HarnessError::KindNotExported { path: path(), kind }),
            _ if exported.is_empty() && !self.info.commands => Err(HarnessError::NoHook { path: path() }),
            _ => Ok(()),
        }
    }

    /// Loads, links and starts the hook.
    pub async fn start(self) -> Result<Running, HarnessError> {
        self.check_kind()?;
        let temp = tempfile::tempdir().map_err(HarnessError::io(FileAction::Create, std::env::temp_dir()))?;
        let work_dir = match &self.work_dir {
            Some(dir) => dir.clone(),
            None => create_dir(temp.path().join("work"))?,
        };
        let mut env = ProcessEnv::new(&work_dir).with_var("AW_HOME", temp.path().join("home").to_string_lossy());
        for (name, value) in &self.vars {
            env = env.with_var(name, value);
        }
        let mut entry = format!(
            "[aw]\nmanifest = 1\ndefaults = false\nlog = {{ stderr = \"info\" }}\n\n[[hook]]\nname = \"{HOOK}\"\npath = {}\n",
            toml::Value::from(self.info.path.to_string_lossy().as_ref()),
        );
        if let Some(kind) = self.kind {
            entry.push_str(&format!("kind = \"{kind}\"\n"));
        }
        for (key, table) in [
            ("config", &self.config),
            ("permissions", &self.permissions),
            ("limits", &self.limits),
        ] {
            if !table.is_empty() {
                entry.push_str(&format!("{key} = {}\n", toml::Value::Table(table.clone())));
            }
        }
        let manifest = Manifest::parse(SourceFile::new(temp.path().join("aw.toml"), entry))?;
        let cache_dir = self.cache_dir.clone().unwrap_or_else(|| temp.path().join("cache"));
        let mut resolved = resolve(manifest, &env, &cache_dir)?;
        let record = Arc::new(Record::default());
        let neighbours = Arc::new(Neighbours::new(
            Script {
                input: self.input,
                model: self.model,
                tools: self.tools,
            },
            Arc::clone(&record),
        ));
        let live = start(
            &mut resolved,
            &env,
            self.terminal.clone(),
            Some(Arc::clone(&neighbours) as _),
            self.conversation.clone(),
        )
        .await?;
        let hook = live.hook(HOOK).ok_or_else(|| HarnessError::NoHook {
            path: self.info.path.clone(),
        })?;
        let kinds = resolved.hook(HOOK).map(|hook| hook.kinds.clone()).unwrap_or_default();
        Ok(Running {
            kinds,
            path: self.info.path.clone(),
            hook,
            live,
            neighbours,
            record,
            terminal: self.terminal,
            conversation: self.conversation,
            status: Vec::new(),
            _temp: temp,
        })
    }
}

fn create_dir(dir: PathBuf) -> Result<PathBuf, HarnessError> {
    std::fs::create_dir_all(&dir).map_err(HarnessError::io(FileAction::Create, &dir))?;
    Ok(dir)
}

/// Resolves a harness manifest without defaults or a driver.
fn resolve(manifest: Manifest, env: &ProcessEnv, cache_dir: &Path) -> Result<ResolvedManifest, HarnessError> {
    let home = AwHome::resolve(env)?;
    Ok(ResolvedManifest::builder(manifest, env, &home)
        .defaults(Defaults::default())
        .overrides(PathOverrides {
            cache_dir: Some(cache_dir.to_path_buf()),
            ..PathOverrides::default()
        })
        .without_driver()
        .build()?)
}

/// Prepares and starts every hook of `manifest`, binding its kinds.
async fn start(
    manifest: &mut ResolvedManifest,
    env: &ProcessEnv,
    terminal: Option<ScriptedTerminal>,
    ends: Option<Arc<dyn crate::StackEnds>>,
    conversation: Vec<Message>,
) -> Result<LiveHooks, HarnessError> {
    let runtime = Runtime::new()?;
    let store = ComponentStore::new(&runtime, manifest.paths());
    let prepared = store
        .prepare(manifest, &mut Lockfile::default(), LockPolicy::Verify, &mut ())
        .await?;
    let mut session = Session::builder(&runtime, &*manifest, &prepared, env).conversation(conversation);
    if let Some(terminal) = terminal {
        session = session.terminal(Arc::new(terminal));
    }
    if let Some(ends) = ends {
        session = session.ends(ends);
    }
    Ok(session.build()?.start())
}

impl LiveModel {
    /// Starts the main model stack of `manifest`, as it would run in
    /// `env`, caching compiled code in `cache_dir`. The manifest's entries
    /// that may be model hooks are loaded: those `kind` narrows to `model`,
    /// and those it does not narrow.
    pub async fn start(mut manifest: Manifest, env: &ProcessEnv, cache_dir: &Path) -> Result<Self, HarnessError> {
        manifest.defaults = false;
        manifest.hooks.retain(|hook| {
            (hook.kinds.is_empty() || hook.kinds.contains(&HookKind::Model)) && hook.stack == StackName::main()
        });
        for hook in &mut manifest.hooks {
            hook.uses.clear();
        }
        let path = manifest.path().to_path_buf();
        if manifest.hooks.is_empty() {
            return Err(HarnessError::NoModel { path });
        }
        let temp = tempfile::tempdir().map_err(HarnessError::io(FileAction::Create, std::env::temp_dir()))?;
        let home = AwHome::resolve(env)?;
        let mut resolved = ResolvedManifest::builder(manifest, env, &home)
            .defaults(Defaults::default())
            .overrides(PathOverrides {
                cache_dir: Some(cache_dir.to_path_buf()),
                state_dir: Some(temp.path().to_path_buf()),
                ..PathOverrides::default()
            })
            .without_driver()
            .build()?;
        let live = start(&mut resolved, env, None, None, Vec::new()).await?;
        let head = resolved
            .stack(HookKind::Model, &StackName::main())
            .next()
            .and_then(|head| live.hook(&head.name))
            .ok_or(HarnessError::NoModel { path })?;
        Ok(Self {
            head,
            live,
            _temp: temp,
        })
    }

    /// Stops the model stack.
    pub async fn stop(self) {
        self.live.stop().await;
    }
}

impl Running {
    /// The kinds the hook joins: every kind its component exports, or the
    /// one [`Harness::kind`] picked.
    pub fn kinds(&self) -> &[HookKind] {
        &self.kinds
    }

    /// The one kind the hook joins, for a call that depends on it.
    pub fn kind(&self) -> Result<HookKind, HarnessError> {
        match self.kinds.as_slice() {
            [kind] => Ok(*kind),
            kinds => Err(HarnessError::SeveralKinds {
                path: self.path.clone(),
                kinds: kinds.to_vec(),
            }),
        }
    }

    /// The record of every call so far: the hook's calls, each followed by
    /// its neighbours' calls and what the hook answered, and what it
    /// logged.
    pub fn record(&self) -> String {
        self.record.text()
    }

    /// The completions a live model gave; see [`Harness::with_live_model`].
    pub fn transcript(&self) -> Transcript {
        self.neighbours.recorded()
    }

    /// The conversation as it is now.
    pub fn conversation(&self) -> Vec<Message> {
        self.live.conversation()
    }

    /// The status lines the hook shows now.
    pub fn status(&self) -> Vec<StatusLine> {
        self.live.status(HOOK)
    }

    /// What the scripted terminal shows, when the hook has one.
    pub fn screen(&self) -> Option<String> {
        self.terminal.as_ref().map(ScriptedTerminal::screen)
    }

    /// Stops the hook.
    pub async fn stop(self) {
        self.live.stop().await;
    }

    /// Records a call, runs it and records its answer and what happened.
    async fn traced<T: Serialize>(
        &mut self,
        call: &str,
        params: Option<String>,
        run: impl Future<Output = HookCall<T>>,
    ) -> HookCall<T> {
        let params = params.map(|params| format!(" {params}")).unwrap_or_default();
        self.record.push(format!("call {call}{params}"));
        let result = run.await;
        self.observe();
        self.record.push(match &result {
            Ok(Ok(value)) => format!("ok {}", json(value)),
            Ok(Err(error)) => format!("error {}", json(error)),
            Err(failure) => format!("failed: {failure}"),
        });
        result
    }

    /// Records the events since the last call, and the conversation and
    /// status lines if they changed.
    fn observe(&mut self) {
        for event in self.live.take_events() {
            self.record.push(match event {
                SessionEvent::Log(record) => format!("  log {}: {}", record.level, record.message),
                SessionEvent::Denied(denial) => format!("  denied: {denial}"),
                SessionEvent::HookFailed(failure) => format!("  failed: {failure}"),
                SessionEvent::Rejected(rejection) => format!("  rejected: {rejection}"),
                // What the terminal is told the session does, not what the
                // hook does.
                SessionEvent::Activity(_) => continue,
            });
        }
        let conversation = self.live.conversation();
        if conversation != self.conversation {
            self.record.push(format!("  conversation {}", json(&conversation)));
            self.conversation = conversation;
        }
        let status = self.live.status(HOOK);
        if status != self.status {
            self.record.push(format!("  status {}", json(&status)));
            self.status = status;
        }
    }

    /// Ends the turn, as the driver does when its call to the input stack
    /// returns: hooks whose settings changed are re-created now.
    async fn end_turn(&mut self) {
        self.live.end_turn().await;
        self.observe();
    }

    /// Runs `line` as if the user typed it, through the session's command
    /// registry, then ends the turn so changed settings apply.
    pub async fn command(&mut self, line: &str) -> Result<Option<Outcome>, CommandError> {
        self.record.push(format!("command {line}"));
        let result = self.live.command(line).await;
        self.observe();
        self.record.push(match &result {
            Ok(Some(outcome)) => format!("ok {}", json(outcome)),
            Ok(None) => "not a command".to_string(),
            Err(error) => format!("error: {error}"),
        });
        self.end_turn().await;
        result
    }

    /// Every command the user can run now, as `/help` lists them.
    pub async fn commands(&mut self) -> Vec<CommandInfo> {
        self.record.push("commands".to_string());
        let commands = self.live.commands().await;
        self.observe();
        for command in &commands {
            let args = command
                .args_hint
                .as_deref()
                .map(|hint| format!(" {hint}"))
                .unwrap_or_default();
            self.record.push(format!(
                "  /{}{args}  {} ({})",
                command.name, command.summary, command.source
            ));
        }
        commands
    }

    /// The session's settings, with every value set so far.
    pub fn settings(&self) -> aw_data::Settings {
        self.live.settings()
    }

    /// `commands.list` of the hook itself.
    pub async fn command_specs(&mut self) -> HookCall<Vec<CommandSpec>> {
        let hook = self.hook.clone();
        self.traced("commands", None, hook.command_specs()).await
    }

    /// `driver.run`.
    pub async fn run(&mut self) -> HookCall<()> {
        let hook = self.hook.clone();
        self.traced("run", None, hook.run()).await
    }

    /// `input.next`, called as the driver calls it: the turn ends when it
    /// returns, so settings it changed apply.
    pub async fn next(&mut self) -> HookCall<Option<Message>> {
        let hook = self.hook.clone();
        let result = self.traced("next", None, hook.next()).await;
        self.end_turn().await;
        result
    }

    /// `input.take-waiting`. Not a turn boundary, so nothing applies when it
    /// returns.
    pub async fn take_waiting(&mut self) -> HookCall<Vec<Message>> {
        let hook = self.hook.clone();
        self.traced("take-waiting", None, hook.take_waiting()).await
    }

    /// `input.waiting`. It never completes for a hook that doesn't queue:
    /// race it against a timeout, and drop it to stop waiting.
    pub async fn waiting(&mut self) -> HookCall<()> {
        let hook = self.hook.clone();
        self.traced("waiting", None, hook.waiting()).await
    }

    /// `context.prepare`.
    pub async fn prepare(&mut self, request: Request) -> HookCall<Request> {
        let hook = self.hook.clone();
        self.traced("prepare", Some(json(&request)), hook.prepare(request))
            .await
    }

    /// `model.complete`: every event of the stream, a failure as the last.
    pub async fn complete(&mut self, request: Request) -> Result<Vec<ModelEvent>, HookFailure> {
        let hook = self.hook.clone();
        let params = json(&request);
        let events = async move { hook.complete(request).await.map(Ok) };
        let traced = self.traced("complete", Some(params), events).await;
        traced.map(Result::unwrap_or_default)
    }

    /// `model.models`.
    pub async fn models(&mut self) -> HookCall<Vec<ModelInfo>> {
        let hook = self.hook.clone();
        self.traced("models", None, hook.models()).await
    }

    /// `tools.list`.
    pub async fn list(&mut self) -> HookCall<Vec<ToolSpec>> {
        let hook = self.hook.clone();
        self.traced("list", None, hook.list()).await
    }

    /// `tools.call`.
    pub async fn call_tool(&mut self, call: ToolCall) -> HookCall<ToolResult> {
        let hook = self.hook.clone();
        self.traced("call", Some(json(&call)), hook.call_tool(call)).await
    }

    /// `gate.check`.
    pub async fn check(&mut self, request: CheckRequest) -> HookCall<Decision> {
        let hook = self.hook.clone();
        self.traced("check", Some(json(&request)), hook.check(request)).await
    }

    /// `prompt.ask`.
    pub async fn ask(&mut self, question: Question) -> HookCall<String> {
        let hook = self.hook.clone();
        self.traced("ask", Some(json(&question)), hook.ask(question)).await
    }

    /// `output.render`.
    pub async fn render(&mut self, events: Vec<ModelEvent>) -> HookCall<()> {
        let hook = self.hook.clone();
        self.traced("render", Some(json(&events)), hook.render(events)).await
    }

    /// `output.notify`.
    pub async fn notify(&mut self, event: Event) -> HookCall<()> {
        let hook = self.hook.clone();
        self.traced("notify", Some(json(&steady(event.clone()))), hook.notify(event))
            .await
    }
}
