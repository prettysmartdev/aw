//! Host-linked stacking.
//!
//! Every hook runs in its own store. Its imports of hook interfaces are host
//! functions that forward each call to the hook that should answer it:
//!
//! - an import of a kind the hook joins goes to the next entry of its stack
//!   of that kind;
//! - an import of another kind goes to the head of the stack `uses` binds
//!   that kind to, else the kind's main stack;
//! - when there is no such hook, the session's [`StackEnds`] answer.
//!
//! `tools.call` is the exception: the host gates every call that enters the
//! tools stack, and bridges its progress and result (see [`tools`]).
//!
//! A hook is linked under the names of the `aw:hooks` contract its
//! component was built against, and called by them, so hooks of the current
//! contract and of the released `0.1.0` stack together (see
//! [`Contract`](crate::wit::Contract) and [`adapter`]).

mod actor;
mod adapter;
mod bridge;
mod names;
mod tools;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aw_data::{HookKind, ProcessEnv, ResolvedHook, ResolvedManifest, StackName};
use futures::future::BoxFuture;
use tokio::task::JoinSet;
use wasmtime::Engine;
use wasmtime::component::{
    Accessor, ComponentNamedList, ComponentType, HasSelf, Lift, Linker, LinkerInstance, Lower, StreamReader, TypedFunc,
};

use crate::bindings::types::{CheckRequest, Decision, Event, HookError, ModelEvent, Question, Request, ToolActivity};
use crate::bindings::{commands, conversation, log, manifest, process, state, status, stdio, terminal, turn};
use crate::component_store::Prepared;
use crate::ends::{StackEnds, TerminalDefaults};
use crate::error::{EngineError, HookFailure, HookRef};
use crate::held::Holding;
use crate::sandbox::{HookCtx, Sandbox, Services};
use crate::session::{Activity, AskReason, SessionEvent};
use crate::wit::{self, Contract};

pub(crate) use actor::HookHandle;
use actor::{Actor, export};
use adapter::EventV01;
pub(crate) use bridge::{Bridged, MAX_COLLECTED};
use bridge::{bridge, into_stream};
use tools::{Caller, Lifecycle, Reporter};
pub(crate) use tools::{Running, call_tool, start_tool};

/// Where each hook's imports go: by hook and kind, the hook that answers
/// them. A missing entry goes to the stack ends. Routes are looked up at
/// call time, so a reload swaps them in one step without relinking the
/// hooks it keeps.
#[derive(Default)]
pub(crate) struct Routes {
    table: std::sync::RwLock<Table>,
    /// Which hook has each tool name, and what the log was told ([`names`]).
    names: std::sync::Mutex<Names>,
    /// Set while the host checks the tool names of a graph it is about to
    /// run: the hooks' `tools.list` calls to each other are the host's
    /// own check then, not calls of a turn.
    checking: AtomicBool,
}

/// The hooks of one tools stack, head first.
type ToolStack = Arc<Vec<HookHandle>>;

/// What the host knows of the tool names of each tools stack.
#[derive(Default)]
struct Names {
    /// By stack and tool name, the hook that has the name: from the last
    /// check, and for a name that was duplicated since, as settled then.
    owners: BTreeMap<(StackName, String), String>,
    /// The names whose duplicates the log was told of since the last
    /// check.
    warned: BTreeSet<(StackName, String)>,
}

/// Every route of one graph.
#[derive(Default)]
struct Table {
    /// By hook and kind, the hook answering its import of that kind.
    imports: BTreeMap<(String, HookKind), HookHandle>,
    /// By hook, the head of the gate stack its `uses` binds, else of the
    /// main one: the gates the host asks about the hook's tool calls.
    gates: BTreeMap<String, HookHandle>,
    /// The head of the main output stack, which the host tells about
    /// tool calls it refused.
    output: Option<HookHandle>,
    /// Every tools stack, by name.
    tools: BTreeMap<StackName, ToolStack>,
    /// By hook, the tools stack its `tools.list` and `tools.call` go to
    /// and the place of the first hook that answers them: after itself
    /// for a hook of the stack, the head for any other.
    views: BTreeMap<String, (StackName, usize)>,
}

impl Routes {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Table> {
        self.table.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The hook answering `hook`'s import of `kind`, if any.
    fn get(&self, hook: &str, kind: HookKind) -> Option<HookHandle> {
        self.read().imports.get(&(hook.to_string(), kind)).cloned()
    }

    /// The head of the gate stack that judges `hook`'s tool calls, if any.
    fn gate(&self, hook: &str) -> Option<HookHandle> {
        self.read().gates.get(hook).cloned()
    }

    /// The head of the main output stack, if any.
    fn output(&self) -> Option<HookHandle> {
        self.read().output.clone()
    }

    /// Replaces every route at once, and returns those replaced.
    fn replace(&self, table: Table) -> Table {
        std::mem::replace(
            &mut *self.table.write().unwrap_or_else(std::sync::PoisonError::into_inner),
            table,
        )
    }

    /// Every tools stack.
    fn tool_stacks(&self) -> BTreeMap<StackName, ToolStack> {
        self.read().tools.clone()
    }

    /// The tools stack `hook`'s tool calls go to, and the hooks of it that
    /// answer them, head first; none when no hook does.
    fn view(&self, hook: &str) -> Option<(StackName, Vec<HookHandle>)> {
        let table = self.read();
        let (stack, from) = table.views.get(hook)?;
        let hooks = table.tools.get(stack)?.get(*from..)?.to_vec();
        (!hooks.is_empty()).then(|| (stack.clone(), hooks))
    }

    fn names(&self) -> std::sync::MutexGuard<'_, Names> {
        self.names.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The hook that has `tool` in `stack`, if the host knows one.
    fn owner(&self, stack: &StackName, tool: &str) -> Option<String> {
        self.names().owners.get(&(stack.clone(), tool.to_string())).cloned()
    }

    /// Remembers that `hook` has `tool` in `stack`.
    fn own(&self, stack: &StackName, tool: &str, hook: String) {
        self.names().owners.insert((stack.clone(), tool.to_string()), hook);
    }

    /// Whether the log was not yet told of the duplicates of `tool` in
    /// `stack`; it is being told now.
    fn warn_once(&self, stack: &StackName, tool: &str) -> bool {
        self.names().warned.insert((stack.clone(), tool.to_string()))
    }

    /// The owners a check found, in place of everything known before.
    fn checked(&self, owners: BTreeMap<(StackName, String), String>) {
        *self.names() = Names {
            owners,
            warned: BTreeSet::new(),
        };
    }

    fn checking(&self) -> bool {
        self.checking.load(Ordering::SeqCst)
    }

    /// The routes of every hook of `manifest`, to the hooks in `handles`.
    fn of(manifest: &ResolvedManifest, handles: &BTreeMap<String, HookHandle>) -> Table {
        let mut table = Table::default();
        let handle = |target: Option<&ResolvedHook>| target.and_then(|target| handles.get(&target.name)).cloned();
        for hook in manifest.hooks() {
            for kind in HookKind::ALL.into_iter().filter(|kind| *kind != HookKind::Driver) {
                if let Some(target) = handle(route(manifest, hook, kind)) {
                    table.imports.insert((hook.name.clone(), kind), target);
                }
            }
            if let Some(gate) = handle(head(manifest, hook, HookKind::Gate)) {
                table.gates.insert(hook.name.clone(), gate);
            }
        }
        table.output = handle(manifest.stack(HookKind::Output, &StackName::main()).next());
        let mut stacks: BTreeMap<StackName, Vec<HookHandle>> = BTreeMap::new();
        for hook in manifest.hooks().iter().filter(|hook| hook.joins(HookKind::Tools)) {
            if let Some(handle) = handles.get(&hook.name) {
                stacks.entry(hook.stack.clone()).or_default().push(handle.clone());
            }
        }
        for hook in manifest.hooks() {
            let view = if hook.joins(HookKind::Tools) {
                let place = stacks
                    .get(&hook.stack)
                    .and_then(|stack| stack.iter().position(|handle| handle.hook().name == hook.name));
                place.map(|place| (hook.stack.clone(), place + 1))
            } else {
                let stack = hook.uses.get(&HookKind::Tools).cloned().unwrap_or_else(StackName::main);
                Some((stack, 0))
            };
            if let Some(view) = view {
                table.views.insert(hook.name.clone(), view);
            }
        }
        table.tools = stacks
            .into_iter()
            .map(|(name, hooks)| (name, Arc::new(hooks)))
            .collect();
        table
    }
}

/// What a reload did to the session's hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconfigured {
    /// Hooks that were not there before, now running.
    pub added: Vec<String>,
    /// Hooks with a new instance: their component, config, grants, limits,
    /// kinds or plugin files changed.
    pub replaced: Vec<String>,
    /// Hooks that are gone. Their state stays on disk.
    pub removed: Vec<String>,
    /// Hooks that keep their instance, though their place may change.
    pub kept: Vec<String>,
}

/// The linked hooks of one session. A hook that joins several kinds is one
/// instance in every stack it joins.
pub(crate) struct Graph {
    engine: Engine,
    env: ProcessEnv,
    services: Arc<Services>,
    ends: Arc<dyn StackEnds>,
    routes: Arc<Routes>,
    handles: BTreeMap<String, HookHandle>,
    /// Hooks linked but not yet started.
    idle: Vec<Actor>,
    /// What each hook runs: the manifest, settings applied, and each
    /// component's digest.
    manifest: ResolvedManifest,
    digests: BTreeMap<String, Option<aw_data::Digest>>,
}

impl Graph {
    /// Links every hook of `manifest` to the hooks its imports resolve to.
    pub(crate) fn link(
        engine: &Engine,
        manifest: &ResolvedManifest,
        prepared: &Prepared,
        env: &ProcessEnv,
        services: &Arc<Services>,
        ends: &Arc<dyn StackEnds>,
    ) -> Result<Self, EngineError> {
        let mut graph = Self {
            engine: engine.clone(),
            env: env.clone(),
            services: Arc::clone(services),
            ends: Arc::clone(ends),
            routes: Arc::new(Routes::default()),
            handles: BTreeMap::new(),
            idle: Vec::new(),
            manifest: manifest.clone(),
            digests: digests(manifest, prepared),
        };
        let base = base_linker(engine).map_err(EngineError::Runtime)?;
        for hook in manifest.hooks() {
            let (handle, actor) = graph.actor(&base, hook, prepared)?;
            graph.handles.insert(hook.name.clone(), handle);
            graph.idle.push(actor);
        }
        graph.routes.replace(Routes::of(manifest, &graph.handles));
        Ok(graph)
    }

    /// Links one hook, its imports routed through the graph's routes.
    fn actor(
        &self,
        base: &Linker<HookCtx>,
        hook: &ResolvedHook,
        prepared: &Prepared,
    ) -> Result<(HookHandle, Actor), EngineError> {
        let link_error = |source| EngineError::Link {
            hook: HookRef::of(hook),
            source,
        };
        let component = prepared
            .component(&hook.name)
            .ok_or_else(|| link_error(wasmtime::format_err!("its component was not prepared")))?;
        let sandbox = Sandbox::new(hook, &self.env)?;
        // The component names one version of `aw:hooks`; its imports are
        // defined, and its exports called, under that version's names.
        let ty = component.component_type();
        let contract = Contract::of(
            ty.imports(&self.engine)
                .map(|(name, _)| name)
                .chain(ty.exports(&self.engine).map(|(name, _)| name)),
        );
        let mut linker = base.clone();
        // The host reports the driver's tool calls as they run; its
        // `tools` route runs them and its `output` route orders the
        // reports among the driver's own events.
        let lifecycle = hook.joins(HookKind::Driver).then(|| Arc::new(Lifecycle::default()));
        let caller = Arc::new(Caller::of(hook, Arc::clone(&self.services), lifecycle.clone()));
        for kind in HookKind::ALL.into_iter().filter(|kind| *kind != HookKind::Driver) {
            // The driver's call to the head of `input` ends a turn: what
            // waits for the turn boundary applies when it returns.
            let turn = (kind == HookKind::Input && hook.joins(HookKind::Driver)).then(|| Arc::clone(&self.services));
            // The driver tells the output stack when turns start, end and
            // fail: the session's activity, which only its calls report.
            let activity =
                (kind == HookKind::Output && hook.joins(HookKind::Driver)).then(|| Arc::clone(&self.services));
            let route = Route {
                calls: Arc::clone(&self.services.registry.boundary.calls),
                interface: contract.interface(kind),
                contract,
                hook: hook.name.clone(),
                kind,
                outsider: !hook.joins(HookKind::Driver) && !hook.joins(kind),
                routes: Arc::clone(&self.routes),
                ends: Arc::clone(&self.ends),
                turn,
                lifecycle: lifecycle.clone().filter(|_| kind == HookKind::Output),
                activity,
                caller: (kind == HookKind::Tools).then(|| Arc::clone(&caller)),
                asker: (kind == HookKind::Prompt).then(|| asker(hook)).flatten(),
                asks: if hook.joins(HookKind::Gate) {
                    AskReason::Permission
                } else {
                    AskReason::Question
                },
            };
            link_kind(&mut linker, kind, route).map_err(link_error)?;
        }
        let pre = linker.instantiate_pre(component).map_err(link_error)?;
        let (handle, inbox) = HookHandle::new(HookRef::of(hook), contract);
        let actor = Actor {
            engine: self.engine.clone(),
            sandbox,
            pre,
            services: Arc::clone(&self.services),
            inbox,
        };
        Ok((handle, actor))
    }

    /// Every hook's handle, by hook name.
    pub(crate) fn handles(&self) -> &BTreeMap<String, HookHandle> {
        &self.handles
    }

    /// Starts the task of every hook not started yet.
    pub(crate) fn spawn(&mut self, tasks: &mut JoinSet<()>) {
        for actor in self.idle.drain(..) {
            tasks.spawn(actor.run(None));
        }
    }

    /// Makes sure no two hooks of a tools stack offer a tool of the same
    /// name, and no hook offers one twice ([`names`]): asks each tools
    /// hook, which must be started, for its list. Remembers which hook has
    /// each name. A stack whose tools cannot be listed is not checked, and
    /// the log says so: it offers no tool until it can be.
    pub(crate) async fn check_tools(&self) -> Result<(), EngineError> {
        let owners = self.tool_owners().await?;
        self.routes.checked(owners);
        Ok(())
    }

    /// The hook that has each tool name of the graph's routes, or the
    /// first name that two have.
    async fn tool_owners(&self) -> Result<BTreeMap<(StackName, String), String>, EngineError> {
        let mut found = BTreeMap::new();
        self.routes.checking.store(true, Ordering::SeqCst);
        let checked = async {
            for (stack, hooks) in self.routes.tool_stacks() {
                let below = Arc::clone(&self.ends).list().await.unwrap_or_default();
                let list_at = |index: usize| tools::list(Target::Hook(hooks[index].clone()));
                let own = match names::attribute(hooks.len(), list_at, below).await {
                    Ok(own) => own,
                    Err(error) => {
                        let mut record = crate::host::LogRecord::new(
                            aw_data::LogLevel::Warn,
                            crate::host::log::HOST,
                            format!(
                                "could not list the tools of the `{stack}` tools stack, so its tool names were not checked for duplicates: {}",
                                crate::session::describe(&error)
                            ),
                        );
                        record.fields.insert("stack".to_string(), stack.as_str().into());
                        self.services.log.write(record);
                        continue;
                    }
                };
                match names::owners(&own) {
                    Ok(owners) => found.extend(
                        owners
                            .into_iter()
                            .map(|(tool, place)| ((stack.clone(), tool), hooks[place].hook().name.clone())),
                    ),
                    Err(duplicate) => {
                        return Err(EngineError::DuplicateTool {
                            tool: crate::host::text::sanitize(&duplicate.tool, crate::host::text::Keep::Plain),
                            first: hooks[duplicate.first].hook().clone(),
                            second: hooks[duplicate.second].hook().clone(),
                        });
                    }
                }
            }
            Ok(())
        }
        .await;
        self.routes.checking.store(false, Ordering::SeqCst);
        checked.map(|()| found)
    }

    /// Replaces the graph with `manifest`'s, whose components `prepared`
    /// holds: links and starts each hook that is new or whose component,
    /// config, grants, limits, kinds or plugin files change, then swaps the routes and
    /// stops the instances of hooks removed or replaced, in one step.
    /// Hooks that stay as they were keep their instance and their linked
    /// component; only where their imports go changes. If anything fails
    /// before the swap, the graph is untouched. After the swap the tool
    /// names of the new graph are checked ([`check_tools`](Self::check_tools));
    /// a duplicate swaps the routes back, stops the new instances and
    /// fails the reload, so the graph runs on as it was.
    ///
    /// Call it at the turn boundary, or at a step boundary the driver
    /// offers (`aw:host/turn.step`) for a change that may apply mid-turn:
    /// either way, when no call but the driver's own is in flight. The
    /// driver runs the whole session, so a manifest that changes it is
    /// refused.
    ///
    /// `running` accounts for settings already applied at a turn boundary.
    /// The graph's manifest predates any such changes.
    pub(crate) async fn reconfigure(
        &mut self,
        manifest: &ResolvedManifest,
        prepared: &Prepared,
        running: &aw_data::Settings,
        tasks: &mut JoinSet<()>,
    ) -> Result<Reconfigured, EngineError> {
        let digests = digests(manifest, prepared);
        let same = |hook: &ResolvedHook| {
            self.manifest.hook(&hook.name).is_some_and(|was| {
                was.source == hook.source
                    && self.digests.get(&hook.name) == digests.get(&hook.name)
                    && self.manifest.plugin_digest_of(was) == manifest.plugin_digest_of(hook)
                    && running.config_for(&was.name).as_ref().unwrap_or(&was.config) == &hook.config
                    && was.grants == hook.grants
                    && was.limits == hook.limits
                    && was.kinds == hook.kinds
            })
        };
        let driver = |manifest: &ResolvedManifest| manifest.driver().map(|driver| driver.name.clone());
        let driver_kept = match manifest.driver() {
            Some(new) => driver(&self.manifest) == Some(new.name.clone()) && same(new),
            None => self.manifest.driver().is_none(),
        };
        if !driver_kept {
            return Err(EngineError::NeedsRestart {
                reasons: vec!["the driver changes, and it runs the whole session".to_string()],
            });
        }
        let base = base_linker(&self.engine).map_err(EngineError::Runtime)?;
        let mut outcome = Reconfigured::default();
        let mut handles = BTreeMap::new();
        let mut started = Vec::new();
        for hook in manifest.hooks() {
            if same(hook)
                && let Some(handle) = self.handles.get(&hook.name)
            {
                handles.insert(hook.name.clone(), handle.clone());
                outcome.kept.push(hook.name.clone());
                continue;
            }
            let (handle, actor) = self.actor(&base, hook, prepared)?;
            let ready = actor.start().await.map_err(|reason| {
                EngineError::Start(HookFailure {
                    hook: HookRef::of(hook),
                    reason,
                })
            })?;
            if self.manifest.hook(&hook.name).is_some() {
                outcome.replaced.push(hook.name.clone());
            } else {
                outcome.added.push(hook.name.clone());
            }
            handles.insert(hook.name.clone(), handle);
            started.push((actor, ready));
        }
        outcome.removed = self
            .manifest
            .hooks()
            .iter()
            .filter(|hook| manifest.hook(&hook.name).is_none())
            .map(|hook| hook.name.clone())
            .collect();
        // The new hooks answer from here on: the tool names are checked
        // on the new routes, with the hooks that stay as they are.
        for (actor, ready) in started {
            tasks.spawn(actor.run(Some(ready)));
        }
        let replaced = self.routes.replace(Routes::of(manifest, &handles));
        match self.tool_owners().await {
            Ok(owners) => self.routes.checked(owners),
            Err(error) => {
                // Back to the routes that ran. Dropping the new hooks'
                // handles ends their tasks, and with them what they
                // started.
                self.routes.replace(replaced);
                return Err(error);
            }
        }
        // Dropping the last handles of removed and replaced hooks ends
        // their tasks once their calls return.
        self.handles = handles;
        self.idle
            .retain(|actor| outcome.kept.contains(&actor.sandbox.hook().name));
        self.manifest = manifest.clone();
        self.digests = digests;
        Ok(outcome)
    }
}

/// Each hook's component digest.
fn digests(manifest: &ResolvedManifest, prepared: &Prepared) -> BTreeMap<String, Option<aw_data::Digest>> {
    manifest
        .hooks()
        .iter()
        .map(|hook| (hook.name.clone(), prepared.digest(&hook.name).copied()))
        .collect()
}

/// The hook that answers `hook`'s import of `kind`, if any.
fn route<'m>(manifest: &'m ResolvedManifest, hook: &ResolvedHook, kind: HookKind) -> Option<&'m ResolvedHook> {
    if hook.joins(kind) {
        return manifest
            .stack(kind, &hook.stack)
            .skip_while(|entry| entry.name != hook.name)
            .nth(1);
    }
    head(manifest, hook, kind)
}

/// The head of the stack of `kind` that `hook`'s `uses` binds, else of the
/// kind's main stack, whether or not `hook` joins `kind`.
fn head<'m>(manifest: &'m ResolvedManifest, hook: &ResolvedHook, kind: HookKind) -> Option<&'m ResolvedHook> {
    let stack = hook.uses.get(&kind).cloned().unwrap_or_else(StackName::main);
    manifest.stack(kind, &stack).next()
}

/// The linker every hook starts from: WASI 0.3, `wasi:config` and the
/// `aw:host` interfaces every hook may import.
fn base_linker(engine: &Engine) -> wasmtime::Result<Linker<HookCtx>> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_config::add_to_linker(&mut linker, HookCtx::config)?;
    state::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    conversation::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    log::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    terminal::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    process::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    status::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    commands::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    manifest::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    stdio::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    turn::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    // The types of each contract a component may be built against; an
    // interface of types alone has nothing to define.
    for contract in [Contract::Current, Contract::Adapted] {
        linker.instance(&contract.types())?;
    }
    Ok(linker)
}

/// Defines the interface of `kind`, forwarding along `route`.
fn link_kind(linker: &mut Linker<HookCtx>, kind: HookKind, route: Route) -> wasmtime::Result<()> {
    let mut instance = linker.instance(&route.interface)?;
    match kind {
        HookKind::Driver => Ok(()),
        HookKind::Input => {
            route.forward(&mut instance, "next", |ends, ()| ends.next())?;
            route.forward_added(&mut instance, "take-waiting", |ends| ends.take_waiting(), false)?;
            route.forward_added(&mut instance, "waiting", |ends| ends.waiting(), true)
        }
        HookKind::Context => route.forward(&mut instance, "prepare", |ends, (request,)| ends.prepare(request)),
        HookKind::Model => {
            route.complete(&mut instance)?;
            route.forward(&mut instance, "models", |ends, ()| ends.models())
        }
        HookKind::Tools => {
            // Listing runs nothing, so it is not gated.
            route.list(&mut instance)?;
            route.tool_call(&mut instance, route.contract)
        }
        HookKind::Gate => route.check(&mut instance),
        HookKind::Prompt => route.ask(&mut instance),
        HookKind::Output => {
            route.render(&mut instance)?;
            route.notify(&mut instance)
        }
    }
}

/// Where one imported interface's calls go: looked up in the graph's
/// routes at each call.
#[derive(Clone)]
struct Route {
    calls: Arc<tokio::sync::RwLock<()>>,
    /// The interface as the importing hook's component names it.
    interface: String,
    /// The contract the importing hook's component was built against.
    contract: Contract,
    /// The importing hook.
    hook: String,
    kind: HookKind,
    /// Whether the importing hook is neither the driver nor on a stack of
    /// `kind`: a hook reaching into a stack it has no part in.
    outsider: bool,
    routes: Arc<Routes>,
    ends: Arc<dyn StackEnds>,
    /// Set on the driver's `input` route: after each call, the changes
    /// that wait for the turn boundary apply.
    turn: Option<Arc<Services>>,
    /// Set on the driver's `output` route: where the session's activity
    /// goes.
    activity: Option<Arc<Services>>,
    /// Set on the driver's `output` route: the host's reports of the
    /// driver's tool calls, which its events are ordered with.
    lifecycle: Option<Arc<Lifecycle>>,
    /// Set on every `tools` route: the importing hook, as the host's
    /// gating of its `tools.call`s needs it.
    caller: Option<Arc<Caller>>,
    /// Set on the `prompt` route of a hook whose questions the host
    /// labels: the name shown as the question's `source`.
    asker: Option<String>,
    /// Why the importing hook's own questions ask the user, used on its
    /// `prompt` route.
    asks: AskReason,
}

/// The name the host shows as the `source` of `hook`'s questions, or none
/// when the hook's own `source` stands.
///
/// Every hook may ask the user through the prompt stack, so the host says
/// who asks: a hook cannot pass its question off as a gate's or another
/// hook's by writing a `source` of its choosing. Two kinds keep theirs. A
/// gate asks about a call and names the hook the call came from, which the
/// host gave it (`origin`). A prompt hook passes on a question it was
/// given, with the `source` it came with.
fn asker(hook: &ResolvedHook) -> Option<String> {
    (!hook.joins(HookKind::Gate) && !hook.joins(HookKind::Prompt)).then(|| hook.name.clone())
}

/// The hook that answers a route, or the stack ends when there is none.
#[derive(Clone)]
enum Target {
    Hook(HookHandle),
    End(Arc<dyn StackEnds>),
}

/// How the stack ends answer one function.
type EndCall<P, T> = fn(Arc<dyn StackEnds>, P) -> BoxFuture<'static, Result<T, HookError>>;

/// How the stack ends answer a function without parameters.
type AddedCall<T> = fn(Arc<dyn StackEnds>) -> BoxFuture<'static, Result<T, HookError>>;

/// Counts a call the hook of `accessor`'s store makes to another hook, with
/// `params`, as in flight until what is returned drops; or says why the
/// call is refused: the hook has as many in flight as it may
/// ([`crate::held`]).
fn in_flight<P: serde::Serialize>(accessor: &Accessor<HookCtx>, params: &P) -> Result<Holding, HookError> {
    accessor
        .with(|mut store| Arc::clone(&store.data_mut().held))
        .call(params)
}

/// The error a caller sees when the hook it called failed.
fn failed(failure: &HookFailure) -> HookError {
    HookError::Failed(failure.to_string())
}

/// What a hook is told when it calls into a stack that only the driver
/// and the stack's own hooks may call.
fn not_yours(hook: &str, kind: HookKind) -> HookError {
    HookError::Denied(format!(
        "`{hook}` is neither the driver nor an {kind} hook, so it may not call the {kind} stack",
        kind = kind.as_str()
    ))
}

impl Route {
    /// Why this route's hook may not call its stack, if it may not: the
    /// user's next message and the screen belong to the driver and to the
    /// hooks of the input and output stacks.
    fn refused(&self) -> Option<HookError> {
        (self.outsider && matches!(self.kind, HookKind::Input | HookKind::Output))
            .then(|| not_yours(&self.hook, self.kind))
    }

    /// Defines `gate.check`. The host says who made the call: a hook that
    /// is neither the driver nor a gate is named as its origin, whatever it
    /// wrote there, so a gate and its question never take it for the
    /// driver.
    fn check(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        if !self.outsider {
            return self.forward(instance, "check", |ends, (request,)| ends.check(request));
        }
        let hook = self.hook.clone();
        let route = self.clone();
        instance.func_wrap_concurrent("check", move |accessor, (mut request,): (CheckRequest,)| {
            let route = route.clone();
            request.origin = Some(hook.clone());
            Box::pin(async move {
                let _flight = match in_flight(accessor, &request) {
                    Ok(flight) => flight,
                    Err(refused) => return Ok((Err(refused),)),
                };
                let _call = route.calls.read().await;
                let result = match &route.target() {
                    Target::End(ends) => Arc::clone(ends).check(request).await,
                    Target::Hook(target) => target
                        .call::<(CheckRequest,), (Result<Decision, HookError>,)>(&route.interface, "check", (request,))
                        .await
                        .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
                };
                Ok((result,))
            })
        })
    }

    /// Defines `prompt.ask`. The host says who asks: the question of a hook
    /// that is neither a gate nor a prompt hook carries that hook's name
    /// as its `source`, whatever the hook wrote there ([`asker`]).
    ///
    /// The host also says why the user is asked: for a permission when the
    /// question is a gate's, through however many prompt hooks it passes,
    /// else to answer a question ([`AskReason`]).
    fn ask(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        let route = self.clone();
        instance.func_wrap_concurrent("ask", move |accessor, (mut question,): (Question,)| {
            let route = route.clone();
            if let Some(asker) = &route.asker {
                question.source = Some(asker.clone());
            }
            Box::pin(async move {
                // The call being served now, before anything is awaited: a
                // prompt hook passes on a question it was asked.
                let passed_on = accessor.with(|mut store| store.data_mut().calls.current()?.ask_reason());
                let reason = passed_on.unwrap_or(route.asks);
                let _flight = match in_flight(accessor, &question) {
                    Ok(flight) => flight,
                    Err(refused) => return Ok((Err(refused),)),
                };
                let _call = route.calls.read().await;
                let result = match &route.target() {
                    Target::End(ends) => Arc::clone(ends).ask(question).await,
                    Target::Hook(target) => ask(target, &route.interface, question, reason)
                        .await
                        .unwrap_or_else(|failure| Err(failed(&failure))),
                };
                Ok((result,))
            })
        })
    }

    /// The hook that answers now, or the stack ends.
    fn target(&self) -> Target {
        match self.routes.get(&self.hook, self.kind) {
            Some(handle) => Target::Hook(handle),
            None => Target::End(Arc::clone(&self.ends)),
        }
    }

    /// Defines `function`, forwarding calls to the target hook or the stack
    /// ends.
    fn forward<P, T>(
        &self,
        instance: &mut LinkerInstance<'_, HookCtx>,
        function: &'static str,
        end: EndCall<P, T>,
    ) -> wasmtime::Result<()>
    where
        P: ComponentNamedList + Lift + Lower + serde::Serialize + Send + Sync + 'static,
        T: ComponentType + Lift + Lower + Send + Sync + 'static,
    {
        let route = self.clone();
        instance.func_wrap_concurrent(function, move |accessor, params: P| {
            let route = route.clone();
            Box::pin(async move {
                if let Some(refused) = route.refused() {
                    return Ok((Err(refused),));
                }
                let _flight = match in_flight(accessor, &params) {
                    Ok(flight) => flight,
                    Err(refused) => return Ok((Err(refused),)),
                };
                // The host's check of a graph's tool names lists through
                // the hooks at a boundary, where no call may start: its
                // own `tools.list` calls are not calls of a turn.
                let _call = if route.kind == HookKind::Tools && route.routes.checking() {
                    None
                } else {
                    Some(route.calls.read().await)
                };
                let result = match &route.target() {
                    Target::End(ends) => end(Arc::clone(ends), params).await,
                    Target::Hook(target) => target
                        .call::<P, (Result<T, HookError>,)>(&route.interface, function, params)
                        .await
                        .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
                };
                if let Some(services) = &route.turn
                    && let Some(config) = crate::commands::end_turn(services).await
                {
                    // The caller is the driver, which runs on: its changed
                    // settings go into the config store it reads.
                    accessor.with(|mut access| access.get().set_config(config));
                }
                Ok((result,))
            })
        })
    }

    /// Defines `function`, without parameters, which a later version of the
    /// interface added (`input.take-waiting` and `input.waiting` in 0.1.1),
    /// forwarding calls to the target hook or the stack ends. A target built
    /// against an earlier version does not export it, and is answered for
    /// as if it were the end of its stack: the adapter that keeps older
    /// hooks loading. The call is never a turn boundary, even on the
    /// driver's route. With `cancellable`, the target stops serving the
    /// call when the caller stops waiting for it, for a call that may never
    /// complete.
    fn forward_added<T>(
        &self,
        instance: &mut LinkerInstance<'_, HookCtx>,
        function: &'static str,
        end: AddedCall<T>,
        cancellable: bool,
    ) -> wasmtime::Result<()>
    where
        T: ComponentType + Lift + Lower + Send + Sync + 'static,
    {
        let route = self.clone();
        instance.func_wrap_concurrent(function, move |accessor, (): ()| {
            let route = route.clone();
            Box::pin(async move {
                if let Some(refused) = route.refused() {
                    return Ok((Err(refused),));
                }
                let _flight = match in_flight(accessor, &()) {
                    Ok(flight) => flight,
                    Err(refused) => return Ok((Err(refused),)),
                };
                let _call = route.calls.read().await;
                let result = match route.target() {
                    Target::End(ends) => end(ends).await,
                    Target::Hook(target) => match target
                        .call_if_exported::<(), (Result<T, HookError>,)>(&route.interface, function, (), cancellable)
                        .await
                    {
                        Ok(Some((result,))) => result,
                        Ok(None) => end(Arc::new(TerminalDefaults)).await,
                        Err(failure) => Err(failed(&failure)),
                    },
                };
                Ok((result,))
            })
        })
    }

    /// Defines `output.notify`, forwarding each event to the target hook or
    /// the stack ends and reporting the activity the driver's events show.
    /// A hook built against `aw:hooks@0.1.0` sends the event in that
    /// contract's shape.
    fn notify(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        let route = self.clone();
        match self.contract {
            Contract::Current => instance.func_wrap_concurrent("notify", move |accessor, (event,): (Event,)| {
                let route = route.clone();
                Box::pin(async move {
                    if let Some(refused) = route.refused() {
                        return Ok((Err(refused),));
                    }
                    let _flight = match in_flight(accessor, &event) {
                        Ok(flight) => flight,
                        Err(refused) => return Ok((Err(refused),)),
                    };
                    let event = match event {
                        Event::Tool(ToolActivity::Progress(mut update)) => {
                            // Tools must send progress up their own stream through
                            // any redacting middleware. Only the driver originates
                            // notifications. Output middleware can relay its update.
                            if route.activity.is_none()
                                && !accessor.with(|mut store| {
                                    store
                                        .data_mut()
                                        .calls
                                        .current()
                                        .is_some_and(|group| group.relays(&update.call_id))
                                })
                            {
                                return Ok((Ok(()),));
                            }
                            update.progress = bridge::cap(update.progress);
                            Event::Tool(ToolActivity::Progress(update))
                        }
                        other => other,
                    };
                    Ok((route.forward_event(event).await,))
                })
            }),
            Contract::Adapted => instance.func_wrap_concurrent("notify", move |accessor, (event,): (EventV01,)| {
                let refused = route.refused();
                let event = Event::from(event);
                let flight = in_flight(accessor, &event);
                let forwarding = match (&refused, &flight) {
                    (None, Ok(_)) => Some(route.clone().forward_event(event)),
                    _ => None,
                };
                Box::pin(async move {
                    let _flight = match (refused, flight) {
                        (Some(refused), _) | (None, Err(refused)) => return Ok((Err(refused),)),
                        (None, Ok(flight)) => flight,
                    };
                    match forwarding {
                        Some(forwarding) => Ok((forwarding.await,)),
                        None => Ok((Ok(()),)),
                    }
                })
            }),
        }
    }

    /// Reports the activity `event` shows, when the route reports
    /// activity, and returns the forwarding of `event`.
    fn forward_event(self, event: Event) -> impl Future<Output = Result<(), HookError>> + Send + 'static {
        if let Some(services) = &self.activity {
            let activity = match &event {
                Event::TurnStart => Some(Activity::TurnStarted),
                Event::TurnEnd => Some(Activity::TurnEnded),
                Event::Error(_) => Some(Activity::TurnFailed),
                _ => None,
            };
            if let Some(activity) = activity {
                if activity == Activity::TurnFailed {
                    services.terminal.turn_failed();
                } else if activity == Activity::TurnStarted {
                    services.terminal.turn_started();
                }
                let _ = services.events.send(SessionEvent::Activity(activity));
            }
        }
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.observe(&event);
        }
        let shown = match (&self.lifecycle, &event) {
            (Some(lifecycle), Event::Tool(ToolActivity::Progress(update))) => lifecycle.shows_progress(&update.call_id),
            _ => true,
        };
        async move {
            if !shown {
                return Ok(());
            }
            if let Some(lifecycle) = &self.lifecycle {
                // The host's reports of the driver's calls that must come
                // first: an abandoned call's line ends before the turn does.
                let reporter = Reporter::new(
                    Arc::clone(&self.routes),
                    Arc::clone(&self.ends),
                    Some(self.hook.clone()),
                );
                lifecycle.settle(&event, &reporter).await;
            }
            match self.target() {
                Target::End(ends) => ends.notify(event).await,
                Target::Hook(target) => notify(&target, event)
                    .await
                    .unwrap_or_else(|failure| Err(failed(&failure))),
            }
        }
    }

    /// Defines `model.complete`, piping the target's event stream back into
    /// the caller's store.
    fn complete(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        let route = self.clone();
        instance.func_wrap_concurrent("complete", move |accessor, (request,): (Request,)| {
            let route = route.clone();
            Box::pin(async move {
                // The call lasts until its stream is over, and counts as
                // in flight that long.
                let flight = match in_flight(accessor, &request) {
                    Ok(flight) => flight,
                    Err(refused) => {
                        let events = Bridged::from_items(vec![ModelEvent::Error(refused)]);
                        return Ok((into_stream(accessor, events, ())?,));
                    }
                };
                let call = Arc::clone(&route.calls).read_owned().await;
                let events = match route.target() {
                    Target::End(ends) => Bridged::from_items(ends.complete(request).await),
                    Target::Hook(target) => complete(&target, route.interface, request)
                        .await
                        .unwrap_or_else(|failure| Bridged::from_items(vec![ModelEvent::Error(failed(&failure))])),
                };
                Ok((into_stream(accessor, events, (call, flight))?,))
            })
        })
    }

    /// Defines `output.render`, piping the caller's event stream into the
    /// target's store.
    fn render(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        let route = self.clone();
        instance.func_wrap_concurrent("render", move |accessor, (events,): (StreamReader<ModelEvent>,)| {
            let route = route.clone();
            Box::pin(async move {
                if let Some(refused) = route.refused() {
                    return Ok((Err(refused),));
                }
                let _flight = match in_flight(accessor, &()) {
                    Ok(flight) => flight,
                    Err(refused) => return Ok((Err(refused),)),
                };
                let _call = route.calls.read().await;
                let mut events = bridge(accessor, events)?;
                // Whether the events ended without a stop or an error.
                let cut_short = Arc::new(AtomicBool::new(false));
                if let Some(services) = route.activity.clone() {
                    // A completion's failure ends the turn without a
                    // separate `error` event: it is in the stream.
                    let settled = Arc::new(AtomicBool::new(false));
                    let ended = (Arc::clone(&settled), Arc::clone(&cut_short));
                    events = events
                        .inspect(move |event| match event {
                            ModelEvent::Error(_) => {
                                settled.store(true, Ordering::Relaxed);
                                turn_failed(&services);
                            }
                            ModelEvent::Stop(_) => settled.store(true, Ordering::Relaxed),
                            _ => {}
                        })
                        .on_end(move || {
                            let (settled, cut_short) = ended;
                            cut_short.store(!settled.load(Ordering::Relaxed), Ordering::Relaxed);
                        });
                }
                let shown = match route.target() {
                    // Ends that show nothing are not given the events,
                    // which could be any number: the stream is read to
                    // its end and nothing of it is kept.
                    Target::End(ends) if !ends.keeps_rendered() => {
                        events.drain().await;
                        ends.render(Vec::new()).await
                    }
                    Target::End(ends) => match events.collect_within(bridge::MAX_COLLECTED).await {
                        Ok(events) => ends.render(events).await,
                        Err((_, too_much)) => Err(too_much.error()),
                    },
                    Target::Hook(target) => render(&target, route.interface, events)
                        .await
                        .unwrap_or_else(|failure| Err(failed(&failure))),
                };
                // Without an interrupt it was the model that cut the answer
                // short, which fails the turn as a completion's error does.
                // A driver ends the stream only once the interrupt is known
                // here, and the driver still waits for this call, so it has
                // not read its next message yet.
                if let Some(services) = &route.activity
                    && cut_short.load(Ordering::Relaxed)
                    && !services.terminal.turn_interrupted()
                {
                    turn_failed(services);
                }
                Ok((shown,))
            })
        })
    }
}

/// Tells the terminal at once, then the frontend, that the turn failed.
fn turn_failed(services: &Services) {
    services.terminal.turn_failed();
    let _ = services.events.send(SessionEvent::Activity(Activity::TurnFailed));
}

/// Calls `output.notify` on `target` with `event`.
///
/// A hook built against `aw:hooks@0.1.0` takes the event in that
/// contract's shape. Its types cannot say a tool call's progress, so such
/// an event is not sent to it at all: it is dropped here, before anything
/// is lowered into the hook, and answered as shown. A stack is a chain, so
/// the output hooks after it do not see that progress either.
pub(crate) async fn notify(target: &HookHandle, event: Event) -> Result<Result<(), HookError>, HookFailure> {
    let interface = wit::interface(HookKind::Output);
    match (target.contract(), event) {
        (Contract::Current, Event::Tool(ToolActivity::Progress(update))) => {
            target
                .run(move |accessor, instance| {
                    Box::pin(async move {
                        let func: TypedFunc<(Event,), (Result<(), HookError>,)> =
                            export(accessor, instance, &interface, "notify")?;
                        let id = update.call_id.clone();
                        let event = Event::Tool(ToolActivity::Progress(update));
                        let staged = accessor.with(|store| func.start_call_concurrent(store, (event,)))?;
                        let group = accessor.with(|mut store| store.data_mut().calls.group(staged.group()));
                        if let Some(group) = &group {
                            group.relay_progress(Some(id));
                        }
                        let result = func.finish_call_concurrent(accessor, staged).await;
                        if let Some(group) = group {
                            group.relay_progress(None);
                        }
                        Ok(result?.0)
                    })
                })
                .await
        }
        (Contract::Current, event) => target
            .call::<(Event,), (Result<(), HookError>,)>(&interface, "notify", (event,))
            .await
            .map(|(result,)| result),
        (Contract::Adapted, event) => match EventV01::of(event) {
            None => Ok(Ok(())),
            Some(event) => target
                .call::<(EventV01,), (Result<(), HookError>,)>(&interface, "notify", (event,))
                .await
                .map(|(result,)| result),
        },
    }
}

/// Calls `prompt.ask` of `interface` on `target` with `question`, marking
/// the call with the `reason` the user is asked, which the key and line
/// reads made during it report.
async fn ask(
    target: &HookHandle,
    interface: &str,
    question: Question,
    reason: AskReason,
) -> Result<Result<String, HookError>, HookFailure> {
    let interface = target.named(interface);
    target
        .run(move |accessor, instance| {
            Box::pin(async move {
                let func: TypedFunc<(Question,), (Result<String, HookError>,)> =
                    export(accessor, instance, &interface, "ask")?;
                let staged = accessor.with(|store| func.start_call_concurrent(store, (question,)))?;
                if let Some(group) = accessor.with(|mut store| store.data_mut().calls.group(staged.group())) {
                    group.asks(reason);
                }
                Ok(func.finish_call_concurrent(accessor, staged).await?.0)
            })
        })
        .await
}

/// Calls `complete` of `interface` on `target`, bridging the events out of
/// its store.
pub(crate) async fn complete(
    target: &HookHandle,
    interface: String,
    request: Request,
) -> Result<Bridged<ModelEvent>, HookFailure> {
    type Complete = TypedFunc<(Request,), (StreamReader<ModelEvent>,)>;
    let interface = target.named(&interface);
    target
        .run(move |accessor, instance| {
            Box::pin(async move {
                let complete: Complete = export(accessor, instance, &interface, "complete")?;
                let (events,) = complete.call_concurrent(accessor, (request,)).await?;
                bridge(accessor, events)
            })
        })
        .await
}

/// Calls `render` of `interface` on `target` with `events`.
pub(crate) async fn render(
    target: &HookHandle,
    interface: String,
    events: Bridged<ModelEvent>,
) -> Result<Result<(), HookError>, HookFailure> {
    type Render = TypedFunc<(StreamReader<ModelEvent>,), (Result<(), HookError>,)>;
    let interface = target.named(&interface);
    target
        .run(move |accessor, instance| {
            Box::pin(async move {
                let events = into_stream(accessor, events, ())?;
                let render: Render = export(accessor, instance, &interface, "render")?;
                Ok(render.call_concurrent(accessor, (events,)).await?.0)
            })
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime::component::Component;

    fn component(engine: &Engine, import: &str) -> Component {
        let wat = format!(
            r#"(component
                (import "{import}" (instance
                    (export "schemes" (func (result (list string))))))
            )"#
        );
        Component::new(engine, wat::parse_str(&wat).unwrap()).unwrap()
    }

    #[test]
    fn the_host_names_every_asker_but_a_gate_and_a_prompt_hook() {
        let root = tempfile::tempdir().unwrap();
        let env = aw_data::ProcessEnv::new(root.path().to_path_buf())
            .with_var("AW_HOME", root.path().join("home").to_string_lossy())
            .with_home_dir(root.path().join("user"));
        let home = aw_data::AwHome::resolve(&env).unwrap();
        let path = root.path().join("aw.toml");
        std::fs::write(
            &path,
            "[aw]\nmanifest = 1\ndefaults = false\n\n[[hook]]\nname = 'fetch'\nkind = 'driver'\npath = './fetch.wasm'\n",
        )
        .unwrap();
        let manifest = ResolvedManifest::builder(aw_data::Manifest::load(&path).unwrap(), &env, &home)
            .defaults(aw_data::Defaults::default())
            .build()
            .unwrap();
        let joining = |kinds: &[HookKind]| {
            let mut hook = manifest.hook("fetch").unwrap().clone();
            hook.kinds = kinds.to_vec();
            asker(&hook)
        };
        // Its question is shown as its own, whatever `source` it wrote.
        for kind in [
            HookKind::Driver,
            HookKind::Input,
            HookKind::Context,
            HookKind::Model,
            HookKind::Tools,
            HookKind::Output,
        ] {
            assert_eq!(joining(&[kind]).as_deref(), Some("fetch"), "{kind:?}");
        }
        // A gate asks for the hook whose call it judges; a prompt hook
        // passes on the question it was given.
        assert_eq!(joining(&[HookKind::Gate]), None);
        assert_eq!(joining(&[HookKind::Prompt, HookKind::Output]), None);
        assert_eq!(joining(&[HookKind::Context, HookKind::Tools, HookKind::Gate]), None);
    }

    #[test]
    fn the_base_linker_no_longer_provides_grants() {
        let mut config = wasmtime::Config::new();
        config.wasm_component_model_async(true);
        let engine = Engine::new(&config).unwrap();
        let linker = base_linker(&engine).unwrap();
        let error = linker
            .instantiate_pre(&component(&engine, "aw:host/grants@0.1.0"))
            .err()
            .expect("aw:host/grants must not be linked");
        assert!(format!("{error:?}").contains("aw:host/grants@0.1.0"), "{error:?}");
    }
}
