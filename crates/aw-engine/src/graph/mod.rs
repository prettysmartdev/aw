//! Host-linked stacking.
//!
//! Every hook runs in its own store. Its imports of hook interfaces are host
//! functions that forward each call to the hook that should answer it:
//!
//! - an import of the hook's own kind goes to the next entry of its stack;
//! - an import of another kind goes to the head of the stack `uses` binds
//!   that kind to, else the kind's main stack;
//! - when there is no such hook, a terminal default answers.

mod actor;
mod bridge;

use std::collections::BTreeMap;
use std::sync::Arc;

use aw_data::{HookKind, ProcessEnv, ResolvedHook, ResolvedManifest, StackName};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use wasmtime::Engine;
use wasmtime::component::{
    ComponentNamedList, ComponentType, HasSelf, Lift, Linker, LinkerInstance, Lower, StreamReader, TypedFunc,
};

use crate::bindings::types::{
    CallOutcome, Decision, HookError, LifecycleEvent, Message, ModelEvent, Question, Rendered, Request, ToolActivity,
    ToolCall, ToolSpec,
};
use crate::bindings::{log, state, terminal};
use crate::component_store::Prepared;
use crate::error::{EngineError, HookFailure, HookRef};
use crate::sandbox::{HookCtx, Sandbox, Services};
use crate::wit;

pub(crate) use actor::HookHandle;
use actor::{Actor, Job, export};
use bridge::{bridge, into_stream};

/// The linked hooks of one session, ready to run.
pub(crate) struct Graph {
    actors: Vec<Actor>,
    driver: HookHandle,
}

impl Graph {
    /// Links every hook of `manifest` to the hooks its imports resolve to.
    pub(crate) fn link(
        engine: &Engine,
        manifest: &ResolvedManifest,
        prepared: &Prepared,
        env: &ProcessEnv,
        services: &Arc<Services>,
    ) -> Result<Self, EngineError> {
        let base = base_linker(engine).map_err(EngineError::Runtime)?;
        let mut handles = BTreeMap::new();
        let mut inboxes: Vec<mpsc::UnboundedReceiver<Job>> = Vec::new();
        for hook in manifest.hooks() {
            let (handle, inbox) = HookHandle::new(HookRef::of(hook));
            handles.insert(hook.name.as_str(), handle);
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
                let target = route(manifest, hook, kind).and_then(|target| handles.get(target.name.as_str()));
                link_kind(&mut linker, kind, target).map_err(link_error)?;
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
        let driver = handles
            .get(manifest.driver().name.as_str())
            .cloned()
            .ok_or_else(|| EngineError::Link {
                hook: HookRef::of(manifest.driver()),
                source: wasmtime::format_err!("the driver is not linked"),
            })?;
        Ok(Self { actors, driver })
    }

    /// Starts every hook's task and returns the driver.
    pub(crate) fn spawn(self, tasks: &mut JoinSet<()>) -> HookHandle {
        for actor in self.actors {
            tasks.spawn(actor.run());
        }
        self.driver
    }
}

/// The hook that answers `hook`'s import of `kind`, if any.
fn route<'m>(manifest: &'m ResolvedManifest, hook: &'m ResolvedHook, kind: HookKind) -> Option<&'m ResolvedHook> {
    if kind == hook.kind {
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
    log::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    terminal::add_to_linker::<_, HasSelf<HookCtx>>(&mut linker, |ctx| ctx)?;
    linker.instance(&format!("aw:hooks/types@{}", wit::HOOKS_VERSION))?;
    Ok(linker)
}

/// Defines the interface of `kind`, forwarding to `target` or answering with
/// the kind's terminal default.
fn link_kind(linker: &mut Linker<HookCtx>, kind: HookKind, target: Option<&HookHandle>) -> wasmtime::Result<()> {
    let name = wit::interface(kind);
    let mut instance = linker.instance(&name)?;
    let route = Route {
        interface: name,
        target: target.cloned(),
    };
    match kind {
        HookKind::Driver => Ok(()),
        HookKind::Input => route.forward(&mut instance, "next", |()| Ok::<Option<Message>, _>(None)),
        HookKind::Context => route.forward(&mut instance, "prepare", |(request,): (Request,)| Ok(request)),
        HookKind::Model => route.complete(&mut instance),
        HookKind::Tools => {
            route.forward(&mut instance, "list", |()| Ok::<Vec<ToolSpec>, _>(Vec::new()))?;
            route.forward(&mut instance, "call", |(_,): (ToolCall,)| Ok(CallOutcome::NotMine))
        }
        HookKind::Gate => route.forward(&mut instance, "check", |(_,): (ToolCall,)| {
            Ok(Decision::Deny("no gate allowed the call".to_string()))
        }),
        HookKind::Prompt => route.forward(&mut instance, "ask", |(_,): (Question,)| {
            Err::<String, _>(HookError::Unsupported)
        }),
        HookKind::Output => {
            route.render(&mut instance)?;
            route.forward(&mut instance, "show-tool", |(_,): (ToolActivity,)| Ok(()))
        }
        HookKind::Lifecycle => route.forward(&mut instance, "notify", |(_,): (LifecycleEvent,)| Ok(())),
    }
}

/// Where one imported interface's calls go.
#[derive(Clone)]
struct Route {
    interface: String,
    target: Option<HookHandle>,
}

/// The error a caller sees when the hook it called failed.
fn failed(failure: &HookFailure) -> HookError {
    HookError::Failed(failure.to_string())
}

impl Route {
    /// Defines `function`, forwarding calls to the target or answering with
    /// `terminal`.
    fn forward<P, T>(
        &self,
        instance: &mut LinkerInstance<'_, HookCtx>,
        function: &'static str,
        terminal: fn(P) -> Result<T, HookError>,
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
                    None => terminal(params),
                    Some(target) => target
                        .call::<P, (Result<T, HookError>,)>(&route.interface, function, params)
                        .await
                        .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
                };
                Ok((result,))
            })
        })
    }

    /// Defines `model.complete`, piping the target's event stream back into
    /// the caller's store.
    fn complete(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        type Complete = TypedFunc<(Request,), (Result<StreamReader<ModelEvent>, HookError>,)>;
        let route = self.clone();
        instance.func_wrap_concurrent("complete", move |accessor, (request,): (Request,)| {
            let route = route.clone();
            Box::pin(async move {
                let Some(target) = route.target else {
                    return Ok((Err(HookError::Unsupported),));
                };
                let interface = route.interface;
                let completed = target
                    .run(move |accessor, instance| {
                        Box::pin(async move {
                            let complete: Complete = export(accessor, instance, &interface, "complete")?;
                            let (result,) = complete.call_concurrent(accessor, (request,)).await?;
                            Ok(match result {
                                Ok(events) => Ok(bridge(accessor, events)?),
                                Err(error) => Err(error),
                            })
                        })
                    })
                    .await;
                let result = match completed {
                    Ok(Ok(events)) => Ok(into_stream(accessor, events)?),
                    Ok(Err(error)) => Err(error),
                    Err(failure) => Err(failed(&failure)),
                };
                Ok((result,))
            })
        })
    }

    /// Defines `output.render`, piping the caller's event stream into the
    /// target's store.
    fn render(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        type Render = TypedFunc<(StreamReader<ModelEvent>,), (Result<Rendered, HookError>,)>;
        let route = self.clone();
        instance.func_wrap_concurrent("render", move |accessor, (mut events,): (StreamReader<ModelEvent>,)| {
            let route = route.clone();
            Box::pin(async move {
                let Some(target) = route.target else {
                    events.close_with(accessor)?;
                    return Ok((Err(HookError::Unsupported),));
                };
                let events = bridge(accessor, events)?;
                let interface = route.interface;
                let rendered = target
                    .run(move |accessor, instance| {
                        Box::pin(async move {
                            let events = into_stream(accessor, events)?;
                            let render: Render = export(accessor, instance, &interface, "render")?;
                            Ok(render.call_concurrent(accessor, (events,)).await?.0)
                        })
                    })
                    .await;
                Ok((rendered.unwrap_or_else(|failure| Err(failed(&failure))),))
            })
        })
    }
}
