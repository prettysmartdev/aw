//! The session's one registry of slash commands, behind `aw:host/commands`,
//! and the turn boundary where changed settings apply.
//!
//! The registry routes a command to where it is answered: a host built-in
//! such as `/set`, a setting's alias such as `/model`, a name
//! `[aw.aliases]` gives a hook's command, or a hook that exports
//! `aw:hooks/commands`. It decides nothing about what a command does and
//! shows nothing itself: failures reach the frontend as
//! [`SessionEvent::Rejected`] and the caller as an error.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use aw_data::{CommandDecl, ResolvedConfig, SettingError, SettingValues, Settings};

use crate::bindings::turn::StepOutcome;
use crate::bindings::types::{Choice, CommandChoice, CommandSpec, HookError, ModelInfo, Outcome, Question};
use crate::error::{FailureReason, HookRef};
use crate::graph::HookHandle;
use crate::sandbox::Services;
use crate::session::{Rejection, SessionEvent};
use crate::wit;

/// A command the host itself answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    /// `/set [<hook>.<key> [<value>]]`: lists or changes run-time settings.
    Set,
    /// `/reload`: reloads the manifest at the next boundary that may take
    /// the change.
    Reload,
}

impl Builtin {
    /// Every built-in, in the order help lists them.
    pub const ALL: [Builtin; 2] = [Builtin::Reload, Builtin::Set];

    /// The name, without `/`.
    pub fn name(self) -> &'static str {
        match self {
            Builtin::Set => "set",
            Builtin::Reload => "reload",
        }
    }

    /// One line saying what it does.
    pub fn summary(self) -> &'static str {
        match self {
            Builtin::Set => "list the settings, or change one for the rest of the session",
            Builtin::Reload => "queue a manifest reload",
        }
    }

    /// Its arguments, for help.
    pub fn args_hint(self) -> Option<&'static str> {
        match self {
            Builtin::Set => Some("[<hook>.<key> [<value>]]"),
            Builtin::Reload => None,
        }
    }

    /// The built-in named `name`.
    pub fn named(name: &str) -> Option<Builtin> {
        Builtin::ALL.into_iter().find(|builtin| builtin.name() == name)
    }
}

/// What `/reload` answers. The host promises no reload mid-turn: whether
/// there is a step boundary is the driver's choice.
const RELOAD_ANSWER: &str = "the manifest reloads when the current driver allows, or next turn";

/// What `source` says of a command the host answers.
pub const BUILTIN_SOURCE: &str = "aw";

/// The most choices a picker offers.
const MAX_CHOICES: usize = 50;

/// One command, as `/help` lists it and the line editor completes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandInfo {
    /// The name to type, without `/`.
    pub name: String,
    /// One line saying what it does.
    pub summary: String,
    /// Its arguments, for help.
    pub args_hint: Option<String>,
    /// `aw`, or the hook it comes from.
    pub source: String,
}

/// Why running a line as a command failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    /// The line names no command.
    #[error("there is no command /{0}")]
    Unknown(String),
    /// The command failed; the user has been shown why.
    #[error("{0}")]
    Failed(String),
}

/// What asked for a reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReloadTrigger {
    /// The manifest file or its lock changed on disk.
    Watcher,
    /// The user typed `/reload`.
    Command,
    /// aw received `SIGHUP`.
    Signal,
    /// A hook edited the manifest through `aw:host/manifest`.
    Manifest,
}

/// What a hook reads from `wasi:config`: keys and their encoded values.
pub(crate) type WasiConfig = Vec<(String, String)>;

/// Where in the driver's loop a reload is offered (`wit.md` rule 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    /// Between two steps of a turn: the driver called `aw:host/turn.step`.
    /// Only a reload that changes nothing but model, context, tools and
    /// gate hooks may apply here.
    Step,
    /// Between turns: the driver's call to the head of the `input` stack
    /// returned. Any reload a running session can take applies here.
    Turn,
}

/// A reload that reached a boundary, for the session to carry out.
pub(crate) struct ReloadRequest {
    pub(crate) trigger: ReloadTrigger,
    /// The boundary it reached.
    pub(crate) boundary: Boundary,
    /// Answered once the reload is done, refused or deferred, with what
    /// came of it.
    done: tokio::sync::oneshot::Sender<StepOutcome>,
    queue: Arc<Mutex<Option<Queued>>>,
    /// A step owns the routes through approval and the swap, even if
    /// the caller stops waiting for its answer.
    step: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
}

/// A reload that waits for a boundary.
struct Queued {
    /// What asked for it first.
    trigger: ReloadTrigger,
    /// Whether a step boundary already found that it waits for the turn
    /// boundary, so later steps need not ask again. A new request clears
    /// it: the manifest may have changed again.
    deferred: bool,
}

/// Changes that wait for the next boundary: the hooks to re-create, with
/// the config each runs with next, and a reload of the manifest.
///
/// The turn boundary is the moment the driver's call to the head of the
/// `input` stack returns (`wit.md` rule 10): no other call is in flight, so
/// no hook is torn down mid-call. Each hook is re-created on its own; one
/// that fails keeps its old instance and config, and the failure is
/// reported. The driver is the exception: its `run` is the session, so its
/// changed settings go into the config store it reads. A reload applies after
/// the re-creations, through the session, which swaps the whole graph or keeps it.
///
/// A step boundary is the moment the driver calls `aw:host/turn.step`
/// while no other hook serves a call. Only a reload is offered there, and
/// the session's frontend decides whether it may apply mid-turn; one it
/// defers stays queued for the turn boundary. Re-creations always wait
/// for the turn boundary.
#[derive(Default)]
pub struct TurnBoundary {
    /// A read guard spans a whole routed operation, including the gaps
    /// between listing, gating and forwarding, or a returned model stream.
    pub(crate) calls: Arc<tokio::sync::RwLock<()>>,
    pending: Mutex<BTreeMap<String, ResolvedConfig>>,
    handles: Mutex<BTreeMap<String, HookHandle>>,
    reload: Arc<Mutex<Option<Queued>>>,
    reloads: Mutex<Option<tokio::sync::mpsc::UnboundedSender<ReloadRequest>>>,
}

impl TurnBoundary {
    pub(crate) fn attach(&self, handles: BTreeMap<String, HookHandle>) {
        *lock(&self.handles) = handles;
    }

    /// Sends reloads that reach the boundary to `reloads`. Without it, as
    /// in the hook test harness, they are dropped.
    pub(crate) fn serve_reloads(&self, reloads: tokio::sync::mpsc::UnboundedSender<ReloadRequest>) {
        *lock(&self.reloads) = Some(reloads);
    }

    /// Reloads the manifest at the next boundary that may take the change:
    /// a step boundary the driver offers, else the turn boundary. Several
    /// requests before it make one reload, named after the first.
    pub fn reload(&self, trigger: ReloadTrigger) {
        lock(&self.reload)
            .get_or_insert(Queued {
                trigger,
                deferred: false,
            })
            .deferred = false;
    }

    /// Re-creates `hook` with `config` at the next turn boundary. A later
    /// change for the same hook replaces an earlier one that has not
    /// applied yet.
    pub fn recreate(&self, hook: &str, config: ResolvedConfig) {
        lock(&self.pending).insert(hook.to_string(), config);
    }

    /// Whether a change waits for the next boundary.
    pub fn is_pending(&self) -> bool {
        !lock(&self.pending).is_empty() || lock(&self.reload).is_some()
    }

    /// Applies what waits: re-creates each hook, in name order. Returns the
    /// hooks that could not be re-created, with why; they keep their old
    /// instance.
    ///
    /// The `driver` is never re-created: its `run` is the session. Its
    /// new config is returned instead, for the caller to put in the config
    /// store the running driver reads.
    pub(crate) async fn apply(&self, driver: Option<&str>) -> (Vec<(HookRef, FailureReason)>, Option<WasiConfig>) {
        let pending = std::mem::take(&mut *lock(&self.pending));
        let mut failed = Vec::new();
        let mut driver_config = None;
        for (hook, config) in pending {
            let Some(handle) = lock(&self.handles).get(&hook).cloned() else {
                continue;
            };
            let config: WasiConfig = match config.values() {
                Ok(config) => config,
                Err(unset) => {
                    let why = unset.missing(&hook).to_string();
                    failed.push((handle.hook().clone(), FailureReason::Refused { why }));
                    continue;
                }
            };
            if driver == Some(hook.as_str()) {
                driver_config = Some(config);
                continue;
            }
            if let Err(reason) = handle.recreate(config).await {
                failed.push((handle.hook().clone(), reason));
            }
        }
        (failed, driver_config)
    }

    /// Offers a reload that waits to the session at `boundary`, and returns
    /// once it is done, refused or deferred, with what came of it. One the
    /// session defers at a step stays queued for the turn boundary, and
    /// later steps answer `deferred` without asking again until another
    /// reload is asked for.
    async fn apply_reload(&self, boundary: Boundary) -> StepOutcome {
        // Never wait for a call to finish. A driver offering a step
        // concurrently with a call must see unchanged and can try again.
        let step = if boundary == Boundary::Step {
            let Ok(guard) = Arc::clone(&self.calls).try_write_owned() else {
                return StepOutcome::Unchanged;
            };
            Some(guard)
        } else {
            None
        };
        let trigger = {
            let mut queued = lock(&self.reload);
            match queued.as_ref() {
                None => return StepOutcome::Unchanged,
                Some(queued) if queued.deferred && boundary == Boundary::Step => return StepOutcome::Deferred,
                Some(_) => queued.take().map(|queued| queued.trigger),
            }
        };
        let Some(trigger) = trigger else {
            return StepOutcome::Unchanged;
        };
        let Some(reloads) = lock(&self.reloads).clone() else {
            return StepOutcome::Unchanged;
        };
        let (done, receiver) = tokio::sync::oneshot::channel();
        let request = ReloadRequest {
            queue: Arc::clone(&self.reload),
            step,
            trigger,
            boundary,
            done,
        };
        if reloads.send(request).is_err() {
            return StepOutcome::Unchanged;
        }
        receiver.await.unwrap_or(StepOutcome::Unchanged)
    }
}

impl ReloadRequest {
    /// Requeue before releasing the routes, even if the guest cancelled
    /// its step while the frontend was asking for approval.
    pub(crate) fn finish(self, outcome: StepOutcome) {
        if outcome == StepOutcome::Deferred && self.boundary == Boundary::Step {
            // Still the first request's reload. One asked for meanwhile
            // makes the next step look again.
            let trigger = self.trigger;
            let mut queued = lock(&self.queue);
            match queued.as_mut() {
                Some(queued) => queued.trigger = trigger,
                None => {
                    *queued = Some(Queued {
                        trigger,
                        deferred: true,
                    });
                }
            }
        }
        drop(self.step);
        let _ = self.done.send(outcome);
    }
}

/// Applies what waits for the turn boundary, reporting each hook that
/// could not be re-created, then a reload. Returns the config the running
/// driver reads from now on, when its settings changed: the caller, which
/// holds the driver's instance, puts it in its config store.
pub(crate) async fn end_turn(services: &Services) -> Option<WasiConfig> {
    let registry = &services.registry;
    let (failed, driver_config) = registry.boundary.apply(registry.driver.as_deref()).await;
    {
        let mut requested = lock(&registry.settings);
        let mut active = lock(&registry.active);
        for (hook, _) in &failed {
            requested.restore_runtime(&hook.name, &active);
        }
        active.clone_from(&requested);
    }
    for (hook, reason) in failed {
        let _ = services
            .events
            .send(SessionEvent::Rejected(Rejection::Recreate { hook, reason }));
    }
    services.registry.boundary.apply_reload(Boundary::Turn).await;
    driver_config
}

/// Offers a queued reload at a step boundary, and says what came of it.
/// Hooks waiting to be re-created with changed settings are left for the
/// turn boundary. The caller has checked that this is a step boundary
/// ([`Registry::between_steps`]).
pub(crate) async fn end_step(services: &Services) -> StepOutcome {
    services.registry.boundary.apply_reload(Boundary::Step).await
}

/// Whether `caller` is at a step boundary: it is the session's `driver`,
/// and of the calls each hook serves (`serving`, by hook name) there is
/// only the driver's own `run`.
fn between_steps<'a>(driver: Option<&str>, caller: &str, mut serving: impl Iterator<Item = (&'a str, usize)>) -> bool {
    driver == Some(caller) && serving.all(|(hook, calls)| if hook == caller { calls <= 1 } else { calls == 0 })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Which hooks of a session the registry routes commands to.
#[derive(Debug, Clone, Default)]
pub(crate) struct CommandHooks {
    /// Hooks that export `aw:hooks/commands`, in manifest order.
    pub(crate) commands: Vec<String>,
    /// Hooks that export `aw:hooks/model`, whose `models` a picker lists.
    pub(crate) models: Vec<String>,
    /// The main input hooks' own commands, head first.
    pub(crate) input: Vec<(String, CommandDecl)>,
}

/// The session's slash commands.
pub(crate) struct Registry {
    /// Includes changes acknowledged by /set, even before they apply.
    settings: Mutex<Settings>,
    /// Values the running instances actually read. Only these may carry
    /// over into the graph at a step boundary.
    active: Mutex<Settings>,
    hooks: Mutex<CommandHooks>,
    /// What each command hook listed last.
    listed: Mutex<Vec<(String, CommandSpec)>>,
    handles: Mutex<BTreeMap<String, HookHandle>>,
    /// The session's driver, which a reload never changes.
    driver: Option<String>,
    pub(crate) boundary: Arc<TurnBoundary>,
}

impl Registry {
    pub(crate) fn new(settings: Settings, hooks: CommandHooks, driver: Option<String>) -> Self {
        Self {
            active: Mutex::new(settings.clone()),
            settings: Mutex::new(settings),
            hooks: Mutex::new(hooks),
            listed: Mutex::new(Vec::new()),
            handles: Mutex::new(BTreeMap::new()),
            driver,
            boundary: Arc::new(TurnBoundary::default()),
        }
    }

    pub(crate) fn attach(&self, handles: BTreeMap<String, HookHandle>) {
        self.boundary.attach(handles.clone());
        *lock(&self.handles) = handles;
    }

    /// Routes to the hooks of a reloaded manifest from now on, with its
    /// settings.
    pub(crate) fn reconfigure(&self, settings: Settings, hooks: CommandHooks, handles: BTreeMap<String, HookHandle>) {
        let mut requested = lock(&self.settings);
        let mut next = settings.clone();
        next.keep_runtime(&requested);
        // Rebase outstanding changes on the new manifest, dropping ones
        // whose hook or runtime setting disappeared. Never send a saved
        // config (which may include secrets) into a replacement hook.
        lock(&self.boundary.pending).retain(|hook, config| {
            let Some(updated) = next.config_for(hook) else {
                return false;
            };
            if Some(&updated) == settings.config_for(hook).as_ref() {
                return false;
            }
            *config = updated;
            true
        });
        *lock(&self.active) = settings;
        *requested = next;
        *lock(&self.hooks) = hooks;
        lock(&self.listed).clear();
        self.attach(handles);
    }

    /// Whether `caller` is at a step boundary: it is the session's driver
    /// and no hook serves a call but the driver its own `run`. The host
    /// counts the calls itself, so a hook cannot have the graph swapped
    /// under a call another hook has in flight.
    pub(crate) fn between_steps(&self, caller: &str) -> bool {
        let handles = lock(&self.handles);
        between_steps(
            self.driver.as_deref(),
            caller,
            handles.iter().map(|(hook, handle)| (hook.as_str(), handle.serving())),
        )
    }

    fn handle(&self, hook: &str) -> Option<HookHandle> {
        lock(&self.handles).get(hook).cloned()
    }

    fn command_hooks(&self) -> Vec<String> {
        lock(&self.hooks).commands.clone()
    }

    /// Asks each command hook but `caller` for its commands. A hook is not
    /// asked while it is the one calling, so no instance is entered twice.
    async fn refresh(&self, caller: &str) {
        let mut listed = Vec::new();
        for hook in self.command_hooks().iter().filter(|hook| *hook != caller) {
            let Some(handle) = self.handle(hook) else { continue };
            let answer = handle
                .call::<(), (Result<Vec<CommandSpec>, HookError>,)>(&wit::commands_interface(), "list", ())
                .await;
            if let Ok((Ok(specs),)) = answer {
                listed.extend(
                    specs
                        .into_iter()
                        .filter(|spec| aw_data::settings::validate_command_name(&spec.name).is_ok())
                        .map(|spec| (hook.clone(), spec)),
                );
            }
        }
        *lock(&self.listed) = listed;
    }

    /// Every command reachable now, sorted by name: built-ins, setting
    /// commands, aliases, the input hooks' own and each hook's, bare when
    /// the name is unique and as `<hook>:<name>` otherwise.
    pub(crate) async fn list(&self, caller: &str) -> Vec<CommandInfo> {
        self.refresh(caller).await;
        self.snapshot()
    }

    fn snapshot(&self) -> Vec<CommandInfo> {
        let settings = lock(&self.settings);
        let listed = lock(&self.listed);
        let mut commands: Vec<CommandInfo> = Builtin::ALL
            .into_iter()
            .map(|builtin| CommandInfo {
                name: builtin.name().to_string(),
                summary: builtin.summary().to_string(),
                args_hint: builtin.args_hint().map(str::to_string),
                source: BUILTIN_SOURCE.to_string(),
            })
            .collect();
        for (name, setting) in settings.commands() {
            commands.push(CommandInfo {
                name: name.to_string(),
                summary: setting.decl.doc.clone(),
                args_hint: Some(format!("[<{}>]", setting.decl.key)),
                source: setting.hook.clone(),
            });
        }
        for (name, hook, command) in settings.command_aliases() {
            let spec = listed
                .iter()
                .find(|(owner, spec)| owner == hook && spec.name == command)
                .map(|(_, spec)| spec);
            commands.push(CommandInfo {
                name: name.to_string(),
                summary: spec.map_or_else(|| format!("/{hook}:{command}"), |spec| spec.summary.clone()),
                args_hint: spec.and_then(|spec| spec.args_hint.clone()),
                source: hook.to_string(),
            });
        }
        for (hook, decl) in &lock(&self.hooks).input {
            if !commands.iter().any(|known| known.name == decl.name) {
                commands.push(CommandInfo {
                    name: decl.name.clone(),
                    summary: decl.summary.clone(),
                    args_hint: None,
                    source: hook.clone(),
                });
            }
        }
        let taken: Vec<String> = commands.iter().map(|command| command.name.clone()).collect();
        for (hook, spec) in listed.iter() {
            let shared =
                taken.contains(&spec.name) || listed.iter().filter(|(_, other)| other.name == spec.name).count() > 1;
            commands.push(CommandInfo {
                name: if shared {
                    format!("{hook}:{}", spec.name)
                } else {
                    spec.name.clone()
                },
                summary: spec.summary.clone(),
                args_hint: spec.args_hint.clone(),
                source: hook.clone(),
            });
        }
        commands.sort_by(|a, b| a.name.cmp(&b.name));
        commands
    }

    /// Runs `line` for `caller`. `Ok(None)` when the line is not a command,
    /// so the caller sends it as a message.
    pub(crate) async fn run(
        &self,
        line: &str,
        caller: &str,
        events: &crate::events::EventSender,
    ) -> Result<Option<Outcome>, CommandError> {
        let Some((name, args)) = parse_line(line) else {
            return Ok(None);
        };
        let reject = |rejection: Rejection| {
            let message = rejection.to_string();
            let _ = events.send(SessionEvent::Rejected(rejection));
            CommandError::Failed(message)
        };
        if let Some(builtin) = Builtin::named(name) {
            return match builtin {
                Builtin::Set => self.set(args).await.map(Some).map_err(reject),
                Builtin::Reload => {
                    self.boundary.reload(ReloadTrigger::Command);
                    Ok(Some(Outcome::Done(Some(RELOAD_ANSWER.to_string()))))
                }
            };
        }
        let setting = lock(&self.settings).by_command(name).map(aw_data::Setting::name);
        if let Some(setting) = setting {
            return self.setting_alias(&setting, name, args).await.map(Some).map_err(reject);
        }
        let alias = lock(&self.settings)
            .command_alias(name)
            .map(|(hook, command)| (hook.to_string(), command.to_string()));
        if let Some((hook, command)) = alias {
            return self
                .invoke(&hook, &command, args, caller)
                .await
                .map(Some)
                .map_err(reject);
        }
        if let Some((hook, command)) = name.rsplit_once(':') {
            let setting = lock(&self.settings)
                .all()
                .iter()
                .find(|setting| {
                    setting.hook == hook && setting.runtime && setting.decl.command.as_deref() == Some(command)
                })
                .map(aw_data::Setting::name);
            if let Some(setting) = setting {
                return self
                    .setting_alias(&setting, command, args)
                    .await
                    .map(Some)
                    .map_err(reject);
            }
            if self.command_hooks().iter().any(|known| known == hook) {
                return self.invoke(hook, command, args, caller).await.map(Some).map_err(reject);
            }
            return Err(CommandError::Unknown(name.to_string()));
        }
        self.refresh(caller).await;
        let owners: Vec<String> = lock(&self.listed)
            .iter()
            .filter(|(_, spec)| spec.name == name)
            .map(|(hook, _)| hook.clone())
            .collect();
        let input_own = lock(&self.hooks).input.iter().any(|(_, decl)| decl.name == name);
        match owners.as_slice() {
            [hook] if !input_own => self.invoke(hook, name, args, caller).await.map(Some).map_err(reject),
            [] => Err(CommandError::Unknown(name.to_string())),
            _ => Err(reject(Rejection::Ambiguous {
                command: name.to_string(),
                hooks: owners,
            })),
        }
    }

    /// `/set`: no arguments lists the run-time settings; a name alone shows
    /// its value or asks for one; a name and a value change it.
    async fn set(&self, args: &str) -> Result<Outcome, Rejection> {
        let (name, value) = split_word(args);
        if name.is_empty() {
            let settings = lock(&self.settings);
            let lines: Vec<String> = settings
                .all()
                .iter()
                .filter(|setting| setting.runtime)
                .map(|setting| {
                    let current = settings.current(setting).map_or_else(
                        || "(unset)".to_string(),
                        |current| format!("{} ({})", current.text, current.layer),
                    );
                    format!("{} = {current}  {}", setting.name(), setting.decl.doc)
                })
                .collect();
            let text = if lines.is_empty() {
                "no setting can change during this session".to_string()
            } else {
                lines.join("\n")
            };
            return Ok(Outcome::Done(Some(text)));
        }
        let setting = lock(&self.settings).named(name).map(aw_data::Setting::name);
        let Some(setting) = setting else {
            let known = lock(&self.settings).runtime_names();
            return Err(Rejection::Setting(SettingError::Unknown {
                name: name.to_string(),
                known,
            }));
        };
        self.setting_command(&setting, &format!("set {setting}"), value).await
    }

    /// A setting's own command, such as `/model` or `/show-usage`: without a
    /// value it toggles a `bool` setting, and otherwise does what
    /// `setting_command` does.
    async fn setting_alias(&self, setting: &str, command: &str, value: &str) -> Result<Outcome, Rejection> {
        if value.trim().is_empty() {
            let toggled = {
                let settings = lock(&self.settings);
                settings
                    .named(setting)
                    .filter(|known| known.decl.ty == aw_data::SettingType::Bool)
                    .map(|known| {
                        let on = settings.current(known).is_some_and(|current| current.text == "true");
                        if on { "false" } else { "true" }
                    })
            };
            if let Some(toggled) = toggled {
                return self.setting_command(setting, command, toggled).await;
            }
        }
        self.setting_command(setting, command, value).await
    }

    /// A setting's command: with a value, changes it; without one, asks for
    /// it with a picker of its values, or shows it when it has none.
    /// `command` is what the picker runs with the answer.
    async fn setting_command(&self, setting: &str, command: &str, value: &str) -> Result<Outcome, Rejection> {
        if value.is_empty() {
            return self.pick(setting, command).await;
        }
        let changed = lock(&self.settings)
            .set_runtime(setting, value)
            .map_err(Rejection::Setting)?;
        let settings = lock(&self.settings);
        let current = settings
            .named(setting)
            .and_then(|known| settings.current(known))
            .map_or_else(String::new, |current| current.text);
        Ok(Outcome::Done(Some(match changed {
            Some(hook) => {
                if let Some(config) = settings.config_for(&hook) {
                    self.boundary.recreate(&hook, config);
                }
                format!("{setting} is now {current}, from the next turn")
            }
            None => format!("{setting} is already {current}"),
        })))
    }

    /// The picker for a setting: its values, the current one marked and
    /// taken on Enter, then `/<command> <answer>`.
    async fn pick(&self, setting: &str, command: &str) -> Result<Outcome, Rejection> {
        let (hook, doc, values, mut choices, current, takes) = {
            let settings = lock(&self.settings);
            let Some(known) = settings.named(setting) else {
                return Err(Rejection::Setting(SettingError::Unknown {
                    name: setting.to_string(),
                    known: settings.runtime_names(),
                }));
            };
            let static_choices: Vec<(String, Option<String>)> =
                known.static_choices().into_iter().map(|value| (value, None)).collect();
            (
                known.hook.clone(),
                known.decl.doc.clone(),
                known.decl.values.clone(),
                static_choices,
                settings.current(known).map(|current| current.text),
                known
                    .takes()
                    .filter(|ty| structured(ty))
                    .map(|ty| (ty.described(), json_example(ty))),
            )
        };
        if values == Some(SettingValues::Models) && lock(&self.hooks).models.contains(&hook) {
            let listed = match self.handle(&hook) {
                Some(handle) => handle
                    .call::<(), (Result<Vec<ModelInfo>, HookError>,)>(
                        &wit::interface(aw_data::HookKind::Model),
                        "models",
                        (),
                    )
                    .await
                    .ok()
                    .and_then(|(answer,)| answer.ok()),
                None => None,
            };
            if let Some(models) = listed.filter(|models| !models.is_empty()) {
                choices = models.into_iter().map(|model| (model.id, model.label)).collect();
            }
        }
        if choices.is_empty() {
            let current = current.unwrap_or_else(|| "unset".to_string());
            return Ok(Outcome::Done(Some(match takes {
                // A structured value: what it takes, written out.
                Some((described, Some(example))) => {
                    format!("{setting} is {current}; it takes {described}, written as JSON, such as {example}")
                }
                Some((described, None)) => format!("{setting} is {current}; it takes {described}, written as JSON"),
                None => format!("{setting} is {current}"),
            })));
        }
        if let Some(current) = &current
            && !choices.iter().any(|(value, _)| value == current)
        {
            choices.insert(0, (current.clone(), None));
        }
        choices.truncate(MAX_CHOICES);
        let marker = current.clone();
        let question = Question {
            text: doc,
            choices: choices
                .into_iter()
                .map(|(key, label)| {
                    let mut label = label.unwrap_or_else(|| key.clone());
                    if marker.as_ref() == Some(&key) {
                        label.push_str(" (current)");
                    }
                    Choice { key, label }
                })
                .collect(),
            default_key: current.clone(),
            source: Some(hook),
            ext: current
                .map(|current| vec![("aw.current".to_string(), serde_json::Value::String(current).to_string())])
                .unwrap_or_default(),
        };
        Ok(Outcome::Choose(CommandChoice {
            question,
            command: command.to_string(),
        }))
    }

    /// Runs `hook`'s command `command` with only that hook's grants.
    async fn invoke(&self, hook: &str, command: &str, args: &str, caller: &str) -> Result<Outcome, Rejection> {
        let Some(handle) = self.handle(hook) else {
            return Err(Rejection::Command {
                hook: hook.to_string(),
                command: command.to_string(),
                message: "the hook is not running".to_string(),
            });
        };
        if hook == caller {
            return Err(Rejection::Command {
                hook: hook.to_string(),
                command: command.to_string(),
                message: "a hook runs its own commands itself, not through aw".to_string(),
            });
        }
        let answer = handle
            .call::<(String, String), (Result<Outcome, HookError>,)>(
                &wit::commands_interface(),
                "invoke",
                (command.to_string(), args.to_string()),
            )
            .await;
        match answer {
            Ok((Ok(outcome),)) => Ok(outcome),
            Ok((Err(error),)) => Err(Rejection::Command {
                hook: hook.to_string(),
                command: command.to_string(),
                message: crate::session::describe(&error),
            }),
            Err(failure) => Err(Rejection::Command {
                hook: hook.to_string(),
                command: command.to_string(),
                message: failure.to_string(),
            }),
        }
    }

    pub(crate) fn active_settings(&self) -> Settings {
        lock(&self.active).clone()
    }

    /// The settings, for the session's frontend and tests.
    pub(crate) fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }
}

/// `/name rest`: the name, which may be qualified as `hook:name`, and the
/// rest, trimmed. None for a line that is not a command, such as a path.
/// Whether a setting's config key takes a list or a table, which `/set`
/// shows written out.
fn structured(ty: &aw_data::ConfigType) -> bool {
    use aw_data::ConfigType;
    matches!(
        ty,
        ConfigType::List(_) | ConfigType::Map(_) | ConfigType::Table(_) | ConfigType::Any { .. }
    )
}

/// A value `ty` takes, as JSON, as `/set` reads it: the type's TOML
/// example, converted; none when it has no literal example.
fn json_example(ty: &aw_data::ConfigType) -> Option<String> {
    let table: toml::Table = toml::from_str(&format!("v = {}", ty.example())).ok()?;
    let value = serde_json::to_value(table.get("v")?).ok()?;
    serde_json::to_string(&value).ok()
}

fn parse_line(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix('/')?;
    let (name, args) = split_word(rest);
    let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | ':' | '.'));
    valid.then_some((name, args))
}

/// The first word and the rest, trimmed.
fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (text, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_settings_show_a_json_example() {
        use aw_data::ConfigType;
        let fields = ConfigType::List(Box::new(ConfigType::Enum(vec!["tokens".into(), "cost".into()])));
        assert!(structured(&fields));
        assert_eq!(json_example(&fields).as_deref(), Some(r#"["tokens"]"#));
        let windows = ConfigType::Map(Box::new(ConfigType::Int));
        assert_eq!(json_example(&windows).as_deref(), Some(r#"{"name":1}"#));
        // `{ … }` is no literal: no example rather than a wrong one.
        assert_eq!(json_example(&ConfigType::Any { secrets: false }), None);
        assert!(!structured(&ConfigType::String));
    }

    #[test]
    fn lines_that_name_commands() {
        assert_eq!(
            parse_line("/model claude-sonnet-5-5 "),
            Some(("model", "claude-sonnet-5-5"))
        );
        assert_eq!(parse_line("  /set"), Some(("set", "")));
        assert_eq!(parse_line("/router:route  cheap"), Some(("router:route", "cheap")));
        assert_eq!(parse_line("/etc/hosts: what is it?"), None);
        assert_eq!(parse_line("/"), None);
        assert_eq!(parse_line("hello /model"), None);
        assert_eq!(parse_line("/Model"), None);
    }

    #[test]
    fn built_ins_are_known_by_name() {
        assert_eq!(Builtin::named("set"), Some(Builtin::Set));
        assert_eq!(Builtin::named("reload"), Some(Builtin::Reload));
        assert_eq!(Builtin::named("model"), None);
        assert!(Builtin::ALL.iter().all(|builtin| !builtin.summary().is_empty()));
    }

    #[tokio::test]
    async fn reload_says_when_the_manifest_reloads() {
        let registry = Registry::new(Settings::default(), CommandHooks::default(), None);
        let (events, _shown) = crate::events::channel();
        let outcome = registry.run("/reload", "input", &events).await.unwrap();
        assert_eq!(
            outcome,
            Some(Outcome::Done(Some(
                "the manifest reloads when the current driver allows, or next turn".to_string()
            )))
        );
        assert!(registry.boundary.is_pending());
    }

    #[test]
    fn only_the_driver_is_between_steps() {
        let serving = [("driver", 1), ("llm", 0), ("tools", 0)];
        assert!(between_steps(Some("driver"), "driver", serving.into_iter()));
        // Any other hook, whatever is in flight, is never at a step boundary.
        assert!(!between_steps(Some("driver"), "tools", serving.into_iter()));
        assert!(!between_steps(
            Some("driver"),
            "tools",
            [("driver", 0), ("tools", 1)].into_iter()
        ));
        // Nor is anyone in a session without a driver.
        assert!(!between_steps(None, "driver", serving.into_iter()));
    }

    #[test]
    fn a_call_in_flight_is_not_between_steps() {
        // Another hook serves a call: a tool still running, say.
        assert!(!between_steps(
            Some("driver"),
            "driver",
            [("driver", 1), ("llm", 0), ("tools", 1)].into_iter()
        ));
        // The driver serves a call besides its own `run`.
        assert!(!between_steps(
            Some("driver"),
            "driver",
            [("driver", 2), ("tools", 0)].into_iter()
        ));
    }

    /// Answers each reload the boundary offers with the next of `answers`,
    /// and returns the boundaries it was offered at.
    fn session(
        boundary: &TurnBoundary,
        answers: Vec<StepOutcome>,
    ) -> tokio::task::JoinHandle<Vec<(ReloadTrigger, Boundary)>> {
        let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel::<ReloadRequest>();
        boundary.serve_reloads(sender);
        tokio::spawn(async move {
            let mut offered = Vec::new();
            for answer in answers {
                let Some(request) = requests.recv().await else { break };
                offered.push((request.trigger, request.boundary));
                request.finish(answer);
            }
            offered
        })
    }

    #[tokio::test]
    async fn a_step_with_nothing_queued_is_unchanged_and_asks_nobody() {
        let boundary = TurnBoundary::default();
        let session = session(&boundary, Vec::new());
        assert_eq!(boundary.apply_reload(Boundary::Step).await, StepOutcome::Unchanged);
        assert_eq!(session.await.unwrap(), []);
    }

    #[tokio::test]
    async fn a_reload_applied_at_a_step_is_no_longer_queued() {
        let boundary = TurnBoundary::default();
        let session = session(&boundary, vec![StepOutcome::Reloaded]);
        boundary.reload(ReloadTrigger::Manifest);
        // The watcher sees the same change: still one reload, the first's.
        boundary.reload(ReloadTrigger::Watcher);
        assert_eq!(boundary.apply_reload(Boundary::Step).await, StepOutcome::Reloaded);
        assert!(!boundary.is_pending());
        assert_eq!(boundary.apply_reload(Boundary::Turn).await, StepOutcome::Unchanged);
        assert_eq!(session.await.unwrap(), [(ReloadTrigger::Manifest, Boundary::Step)]);
    }

    #[tokio::test]
    async fn a_reload_deferred_at_a_step_waits_for_the_turn() {
        let boundary = TurnBoundary::default();
        let session = session(
            &boundary,
            vec![StepOutcome::Deferred, StepOutcome::Deferred, StepOutcome::Reloaded],
        );
        boundary.reload(ReloadTrigger::Watcher);
        assert_eq!(boundary.apply_reload(Boundary::Step).await, StepOutcome::Deferred);
        assert!(boundary.is_pending(), "it stays queued");
        // Later steps answer without asking the session again.
        assert_eq!(boundary.apply_reload(Boundary::Step).await, StepOutcome::Deferred);
        // Until another reload is asked for: the manifest may differ now.
        boundary.reload(ReloadTrigger::Command);
        assert_eq!(boundary.apply_reload(Boundary::Step).await, StepOutcome::Deferred);
        // The turn boundary takes it, named after the first request.
        assert_eq!(boundary.apply_reload(Boundary::Turn).await, StepOutcome::Reloaded);
        assert!(!boundary.is_pending());
        assert_eq!(
            session.await.unwrap(),
            [
                (ReloadTrigger::Watcher, Boundary::Step),
                (ReloadTrigger::Watcher, Boundary::Step),
                (ReloadTrigger::Watcher, Boundary::Turn),
            ]
        );
    }

    #[tokio::test]
    async fn cancelling_a_step_keeps_routes_locked_and_does_not_lose_a_deferral() {
        let boundary = Arc::new(TurnBoundary::default());
        let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
        boundary.serve_reloads(sender);
        boundary.reload(ReloadTrigger::Watcher);
        let driver = Arc::clone(&boundary);
        let step = tokio::spawn(async move { driver.apply_reload(Boundary::Step).await });
        let request = requests.recv().await.unwrap();
        step.abort();
        assert!(step.await.is_err());
        assert!(boundary.calls.try_read().is_err());
        request.finish(StepOutcome::Deferred);
        assert!(boundary.calls.try_read().is_ok());
        assert_eq!(boundary.apply_reload(Boundary::Step).await, StepOutcome::Deferred);
        let session = session(&boundary, vec![StepOutcome::Reloaded]);
        assert_eq!(boundary.apply_reload(Boundary::Turn).await, StepOutcome::Reloaded);
        assert_eq!(session.await.unwrap(), [(ReloadTrigger::Watcher, Boundary::Turn)]);
    }

    #[tokio::test]
    async fn a_step_leaves_changed_settings_for_the_turn() {
        let boundary = TurnBoundary::default();
        let session = session(&boundary, vec![StepOutcome::Reloaded]);
        boundary.recreate("driver", ResolvedConfig::default());
        boundary.reload(ReloadTrigger::Command);
        assert_eq!(boundary.apply_reload(Boundary::Step).await, StepOutcome::Reloaded);
        assert!(boundary.is_pending(), "the re-creation still waits");
        assert_eq!(lock(&boundary.pending).len(), 1);
        session.await.unwrap();
    }

    #[tokio::test]
    async fn a_config_with_an_unset_variable_never_reaches_a_hook() {
        let table: toml::Table = [(
            "key".to_string(),
            toml::Value::Table([("env".to_string(), "UNSET".into())].into_iter().collect()),
        )]
        .into_iter()
        .collect();
        let config = aw_data::manifest::HookConfig {
            table,
            location: aw_data::SourceFile::new("aw.toml", "x").location(0..1),
            locations: aw_data::ConfigLocations::default(),
        };
        let config = ResolvedConfig::resolve(
            &config,
            "driver",
            &aw_data::ProcessEnv::new("/"),
            aw_data::UnsetVariables::Reported,
        )
        .unwrap();
        let boundary = TurnBoundary::default();
        let hook = HookRef {
            name: "driver".to_string(),
            location: None,
        };
        let (handle, _inbox) = HookHandle::new(hook, crate::wit::Contract::Current);
        boundary.attach(BTreeMap::from([("driver".to_string(), handle)]));
        boundary.recreate("driver", config);
        let (failed, driver_config) = boundary.apply(Some("driver")).await;
        assert_eq!(driver_config, None);
        assert_eq!(
            failed[0].1,
            FailureReason::Refused {
                why: "hook `driver` reads its config from UNSET, which is not set".into()
            }
        );
    }

    #[tokio::test]
    async fn the_turn_boundary_hands_the_driver_its_changed_config() {
        let boundary = TurnBoundary::default();
        let hook = HookRef {
            name: "driver".to_string(),
            location: None,
        };
        let (handle, _inbox) = HookHandle::new(hook, crate::wit::Contract::Current);
        boundary.attach(BTreeMap::from([("driver".to_string(), handle)]));
        let mut config = ResolvedConfig::default();
        config.set("reload", "next-turn".into());
        boundary.recreate("driver", config);

        // Nothing serves the handle: a re-creation would fail. The driver
        // is not re-created; its config comes back for its config store.
        let (failed, driver_config) = boundary.apply(Some("driver")).await;
        assert!(failed.is_empty());
        assert_eq!(
            driver_config,
            Some(vec![("reload".to_string(), "next-turn".to_string())])
        );
        assert!(!boundary.is_pending());
    }
}
