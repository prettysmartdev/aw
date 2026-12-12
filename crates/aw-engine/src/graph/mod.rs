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

mod actor;
mod bridge;

use std::collections::BTreeMap;
use std::sync::Arc;

use aw_data::{HookKind, ProcessEnv, ResolvedHook, ResolvedManifest, StackName};
use futures::future::BoxFuture;
use tokio::task::JoinSet;
use wasmtime::Engine;
use wasmtime::component::{
    ComponentNamedList, ComponentType, HasSelf, Lift, Linker, LinkerInstance, Lower, StreamReader, TypedFunc,
};

use crate::bindings::types::{HookError, ModelEvent, Request};
use crate::bindings::{commands, conversation, log, process, state, status, terminal};
use crate::component_store::Prepared;
use crate::ends::StackEnds;
use crate::error::{EngineError, HookFailure, HookRef};
use crate::sandbox::{HookCtx, Sandbox, Services};
use crate::wit;

pub(crate) use actor::HookHandle;
use actor::{Actor, Inbox, export};
pub(crate) use bridge::Bridged;
use bridge::{bridge, into_stream};

/// The linked hooks of one session, ready to run. A hook that joins several
/// kinds is one instance in every stack it joins.
pub(crate) struct Graph {
    actors: Vec<Actor>,
    handles: BTreeMap<String, HookHandle>,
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
        let base = base_linker(engine).map_err(EngineError::Runtime)?;
        let mut handles = BTreeMap::new();
        let mut inboxes: Vec<Inbox> = Vec::new();
        for hook in manifest.hooks() {
            let (handle, inbox) = HookHandle::new(HookRef::of(hook));
            handles.insert(hook.name.clone(), handle);
            inboxes.push(inbox);
        }
        let mut actors = Vec::new();
        for (hook, inbox) in manifest.hooks().iter().zip(inboxes) {
            let link_error = |source| EngineError::Link {
                hook: HookRef::of(hook),
                source,
            };
            let component = prepared
                .component(&hook.name)
                .ok_or_else(|| link_error(wasmtime::format_err!("its component was not prepared")))?;
            let sandbox = Sandbox::new(hook, env)?;
            let mut linker = base.clone();
            for kind in HookKind::ALL.into_iter().filter(|kind| *kind != HookKind::Driver) {
                let target = match route(manifest, hook, kind).and_then(|target| handles.get(&target.name)) {
                    Some(handle) => Target::Hook(handle.clone()),
                    None => Target::End(Arc::clone(ends)),
                };
                // The driver's call to the head of `input` ends a turn: what
                // waits for the turn boundary applies when it returns.
                let turn = (kind == HookKind::Input && hook.joins(HookKind::Driver)).then(|| Arc::clone(services));
                link_kind(&mut linker, kind, target, turn).map_err(link_error)?;
            }
            let pre = linker.instantiate_pre(component).map_err(link_error)?;
            actors.push(Actor {
                engine: engine.clone(),
                sandbox,
                pre,
                services: Arc::clone(services),
                inbox,
            });
        }
        Ok(Self { actors, handles })
    }

    /// Every hook's handle, by hook name.
    pub(crate) fn handles(&self) -> &BTreeMap<String, HookHandle> {
        &self.handles
    }

    /// Starts every hook's task and returns their handles, by hook name.
    pub(crate) fn spawn(self, tasks: &mut JoinSet<()>) -> BTreeMap<String, HookHandle> {
        for actor in self.actors {
            tasks.spawn(actor.run());
        }
        self.handles
    }
}

/// The hook that answers `hook`'s import of `kind`, if any.
fn route<'m>(manifest: &'m ResolvedManifest, hook: &'m ResolvedHook, kind: HookKind) -> Option<&'m ResolvedHook> {
    if hook.joins(kind) {
        return manifest
            .stack(kind, &hook.stack)
            .skip_while(|entry| entry.name != hook.name)
            .nth(1);
    }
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
    linker.instance(&format!("aw:hooks/types@{}", wit::HOOKS_VERSION))?;
    Ok(linker)
}

/// Defines the interface of `kind`, forwarding to `target`.
fn link_kind(
    linker: &mut Linker<HookCtx>,
    kind: HookKind,
    target: Target,
    turn: Option<Arc<Services>>,
) -> wasmtime::Result<()> {
    let name = wit::interface(kind);
    let mut instance = linker.instance(&name)?;
    let route = Route {
        interface: name,
        target,
        turn,
    };
    match kind {
        HookKind::Driver => Ok(()),
        HookKind::Input => route.forward(&mut instance, "next", |ends, ()| ends.next()),
        HookKind::Context => route.forward(&mut instance, "prepare", |ends, (request,)| ends.prepare(request)),
        HookKind::Model => {
            route.complete(&mut instance)?;
            route.forward(&mut instance, "models", |ends, ()| ends.models())
        }
        HookKind::Tools => {
            route.forward(&mut instance, "list", |ends, ()| ends.list())?;
            route.forward(&mut instance, "call", |ends, (call,)| ends.call(call))
        }
        HookKind::Gate => route.forward(&mut instance, "check", |ends, (request,)| ends.check(request)),
        HookKind::Prompt => route.forward(&mut instance, "ask", |ends, (question,)| ends.ask(question)),
        HookKind::Output => {
            route.render(&mut instance)?;
            route.forward(&mut instance, "notify", |ends, (event,)| ends.notify(event))
        }
    }
}

/// Where one imported interface's calls go.
#[derive(Clone)]
struct Route {
    interface: String,
    target: Target,
    /// Set on the driver's `input` route: after each call, the changes
    /// that wait for the turn boundary apply.
    turn: Option<Arc<Services>>,
}

/// The hook that answers a route, or the stack ends when there is none.
#[derive(Clone)]
enum Target {
    Hook(HookHandle),
    End(Arc<dyn StackEnds>),
}

/// How the stack ends answer one function.
type EndCall<P, T> = fn(Arc<dyn StackEnds>, P) -> BoxFuture<'static, Result<T, HookError>>;

/// The error a caller sees when the hook it called failed.
fn failed(failure: &HookFailure) -> HookError {
    HookError::Failed(failure.to_string())
}

impl Route {
    /// Defines `function`, forwarding calls to the target hook or the stack
    /// ends.
    fn forward<P, T>(
        &self,
        instance: &mut LinkerInstance<'_, HookCtx>,
        function: &'static str,
        end: EndCall<P, T>,
    ) -> wasmtime::Result<()>
    where
        P: ComponentNamedList + Lift + Lower + Send + Sync + 'static,
        T: ComponentType + Lift + Lower + Send + Sync + 'static,
    {
        let route = self.clone();
        instance.func_wrap_concurrent(function, move |_, params: P| {
            let route = route.clone();
            Box::pin(async move {
                let result = match &route.target {
                    Target::End(ends) => end(Arc::clone(ends), params).await,
                    Target::Hook(target) => target
                        .call::<P, (Result<T, HookError>,)>(&route.interface, function, params)
                        .await
                        .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
                };
                if let Some(services) = &route.turn {
                    crate::commands::end_turn(services).await;
                }
                Ok((result,))
            })
        })
    }

    /// Defines `model.complete`, piping the target's event stream back into
    /// the caller's store.
    fn complete(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        let route = self.clone();
        instance.func_wrap_concurrent("complete", move |accessor, (request,): (Request,)| {
            let route = route.clone();
            Box::pin(async move {
                let events = match route.target {
                    Target::End(ends) => Bridged::from_items(ends.complete(request).await),
                    Target::Hook(target) => complete(&target, route.interface, request)
                        .await
                        .unwrap_or_else(|failure| Bridged::from_items(vec![ModelEvent::Error(failed(&failure))])),
                };
                Ok((into_stream(accessor, events)?,))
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
                let events = bridge(accessor, events)?;
                let shown = match route.target {
                    Target::End(ends) => ends.render(events.collect().await).await,
                    Target::Hook(target) => render(&target, route.interface, events)
                        .await
                        .unwrap_or_else(|failure| Err(failed(&failure))),
                };
                Ok((shown,))
            })
        })
    }
}

/// Calls `complete` of `interface` on `target`, bridging the events out of
/// its store.
pub(crate) async fn complete(
    target: &HookHandle,
    interface: String,
    request: Request,
) -> Result<Bridged<ModelEvent>, HookFailure> {
    type Complete = TypedFunc<(Request,), (StreamReader<ModelEvent>,)>;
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
    target
        .run(move |accessor, instance| {
            Box::pin(async move {
                let events = into_stream(accessor, events)?;
                let render: Render = export(accessor, instance, &interface, "render")?;
                Ok(render.call_concurrent(accessor, (events,)).await?.0)
            })
        })
        .await
}
