//! The host's route for `tools.call` (`security.md` rule 9).
//!
//! Every call that enters the tools stack is checked by the gates, which
//! the host calls itself; no hook, the driver included, is trusted to ask
//! them. The host judges nothing about a call: it refuses only what the
//! rule names (a hook that may not call tools, a tool the stack does not
//! list, a gate's rewrite to another tool) and otherwise does what the
//! gates decide.
//!
//! A tools hook's call to the next tools hook passes ungated only when it
//! is a call the host forwarded into that hook and still has in flight,
//! unchanged: middleware passing the call it was given down the stack.
//! Every other call it makes is gated with the hook as `origin`, so the
//! gates run once per call, not once per layer.

use std::sync::Arc;

use aw_data::{HookKind, LogLevel, ResolvedHook};
use wasmtime::component::LinkerInstance;

use super::actor::InFlight;
use super::{HookHandle, Route, Target, failed};
use crate::bindings::types::{
    CheckRequest, Decision, Event, HookError, ToolActivity, ToolCall, ToolRefusal, ToolResult, ToolSpec,
};
use crate::ends::StackEnds;
use crate::host::LogRecord;
use crate::host::log::HOST;
use crate::sandbox::{HookCtx, Services};
use crate::session::describe;
use crate::wit;

/// The hook calling `tools.call` through a route, as the gating needs it.
pub(super) struct Caller {
    name: String,
    /// The driver: its calls carry no `origin`, and it reports its own
    /// refusals.
    driver: bool,
    /// Joins `tools`: a middleware, which may pass down its in-flight calls.
    joins_tools: bool,
    /// Refused every `tools.call` outright.
    barred: bool,
    /// The calls the host forwarded into this hook and still has in flight.
    in_flight: Arc<InFlight>,
    services: Arc<Services>,
}

impl Caller {
    pub(super) fn of(hook: &ResolvedHook, in_flight: Arc<InFlight>, services: Arc<Services>) -> Self {
        Self {
            name: hook.name.clone(),
            driver: hook.joins(HookKind::Driver),
            joins_tools: hook.joins(HookKind::Tools),
            barred: barred(hook),
            in_flight,
            services,
        }
    }
}

/// Whether `hook` is refused every `tools.call` outright: it joins `gate`,
/// `prompt` or `output` and not `tools`, so a gate cannot run what it
/// judges and a hook that shows or asks cannot act.
pub(super) fn barred(hook: &ResolvedHook) -> bool {
    !hook.joins(HookKind::Tools)
        && [HookKind::Gate, HookKind::Prompt, HookKind::Output]
            .into_iter()
            .any(|kind| hook.joins(kind))
}

/// Why the host did not forward a call: the error the caller gets, and
/// the reason shown to the user, naming the calling hook.
struct Refused {
    error: HookError,
    shown: String,
}

impl Refused {
    /// The caller may not call tools at all.
    fn barred(hook: &str) -> Self {
        let reason = format!("hook `{hook}` may not call tools");
        Self {
            error: HookError::Denied(reason.clone()),
            shown: reason,
        }
    }

    /// The call was refused, or failed before any tool ran, with `error`.
    fn call(hook: &str, call: &ToolCall, error: HookError) -> Self {
        Self {
            shown: format!("hook `{hook}` called `{}`: {}", call.name, describe(&error)),
            error,
        }
    }
}

/// The reason a call to a tool the stack does not list is refused with.
pub(crate) fn unlisted(call: &ToolCall) -> String {
    format!("there is no tool named `{}`", call.name)
}

/// The reason a gate's `allow` that names another tool is refused with.
pub(crate) const RETARGETED: &str = "the gate rewrote the call to another tool";

impl Route {
    /// Defines `tools.call` through the host's gating.
    pub(super) fn tool_call(&self, instance: &mut LinkerInstance<'_, HookCtx>) -> wasmtime::Result<()> {
        let route = self.clone();
        instance.func_wrap_concurrent("call", move |_, (call,): (ToolCall,)| {
            let route = route.clone();
            Box::pin(async move {
                let _call = route.calls.read().await;
                Ok((route.call_tool(call).await,))
            })
        })
    }

    /// Runs `call` if the gates allow it, else refuses it.
    async fn call_tool(&self, call: ToolCall) -> Result<ToolResult, HookError> {
        let Some(caller) = self.caller.clone() else {
            // Only `tools` routes are linked through here, and each has
            // its caller; refuse rather than run a call ungated.
            return Err(HookError::Denied(Refused::barred(&self.hook).shown));
        };
        if caller.joins_tools && caller.in_flight.contains(&call) {
            return forward(self.target(), call).await;
        }
        match self.gate(&caller, &call).await {
            Ok(allowed) => forward(self.target(), allowed).await,
            Err(refused) => {
                if !caller.driver {
                    self.report(&caller, &call, refused.shown).await;
                }
                Err(refused.error)
            }
        }
    }

    /// The call to forward, as the gates allowed it, or why not.
    async fn gate(&self, caller: &Caller, call: &ToolCall) -> Result<ToolCall, Refused> {
        if caller.barred {
            return Err(Refused::barred(&caller.name));
        }
        let refused = |error| Refused::call(&caller.name, call, error);
        let listed = list(self.target()).await.map_err(refused)?;
        let Some(spec) = listed.into_iter().find(|spec| spec.name == call.name) else {
            return Err(refused(HookError::Denied(unlisted(call))));
        };
        let request = CheckRequest {
            call: call.clone(),
            spec: Some(spec),
            origin: (!caller.driver).then(|| caller.name.clone()),
            ext: Vec::new(),
        };
        let gate = self.routes.gate(&caller.name);
        match check(gate, &self.ends, request).await.map_err(refused)? {
            Decision::Deny(reason) => Err(refused(HookError::Denied(reason))),
            Decision::Allow(allowed) if allowed.name != call.name => {
                Err(refused(HookError::Denied(RETARGETED.to_string())))
            }
            Decision::Allow(allowed) => Ok(ToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                arguments: allowed.arguments,
            }),
        }
    }

    /// Logs a refusal of a hook's call and shows it to the user through the
    /// head of the main output stack, as refused tool activity.
    async fn report(&self, caller: &Caller, call: &ToolCall, reason: String) {
        let mut record = LogRecord::new(LogLevel::Warn, HOST, format!("refused a tool call: {reason}"));
        record.fields.insert("hook".to_string(), caller.name.clone().into());
        record.fields.insert("tool".to_string(), call.name.clone().into());
        record.fields.insert("reason".to_string(), reason.clone().into());
        caller.services.log.write(record);
        let event = Event::Tool(ToolActivity::Refused(ToolRefusal {
            call: call.clone(),
            reason,
        }));
        match self.routes.output() {
            Some(output) => {
                let _ = output
                    .call::<(Event,), (Result<(), HookError>,)>(&wit::interface(HookKind::Output), "notify", (event,))
                    .await;
            }
            None => {
                let _ = Arc::clone(&self.ends).notify(event).await;
            }
        }
    }
}

/// Forwards `call` to `target`, the next hook of the tools stack or its end.
async fn forward(target: Target, call: ToolCall) -> Result<ToolResult, HookError> {
    match target {
        Target::End(ends) => ends.call(call).await,
        Target::Hook(hook) => call_tool(&hook, call)
            .await
            .unwrap_or_else(|failure| Err(failed(&failure))),
    }
}

/// Calls `tools.call` on `target`, holding the call in flight there while
/// it runs, so the hook may pass it down ungated.
pub(crate) async fn call_tool(
    target: &HookHandle,
    call: ToolCall,
) -> Result<Result<ToolResult, HookError>, crate::error::HookFailure> {
    let _in_flight = target.in_flight().enter(call.clone());
    target
        .call::<(ToolCall,), (Result<ToolResult, HookError>,)>(&wit::interface(HookKind::Tools), "call", (call,))
        .await
        .map(|(result,)| result)
}

/// The tools `target` lists.
async fn list(target: Target) -> Result<Vec<ToolSpec>, HookError> {
    match target {
        Target::End(ends) => ends.list().await,
        Target::Hook(hook) => hook
            .call::<(), (Result<Vec<ToolSpec>, HookError>,)>(&wit::interface(HookKind::Tools), "list", ())
            .await
            .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
    }
}

/// `gate`'s decision on `request`, or the end of the gate stack's.
async fn check(
    gate: Option<HookHandle>,
    ends: &Arc<dyn StackEnds>,
    request: CheckRequest,
) -> Result<Decision, HookError> {
    match gate {
        None => Arc::clone(ends).check(request).await,
        Some(gate) => gate
            .call::<(CheckRequest,), (Result<Decision, HookError>,)>(
                &wit::interface(HookKind::Gate),
                "check",
                (request,),
            )
            .await
            .map_or_else(|failure| Err(failed(&failure)), |(result,)| result),
    }
}
