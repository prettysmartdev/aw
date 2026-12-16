//! `aw:host/turn`: where the driver is in its turn.
//!
//! A driver that calls `step` between steps lets a queued manifest reload
//! apply there, if it only changes hooks that may change mid-turn
//! (`wit.md` rule 10). The host does not take the caller's word for it:
//! only the session's driver is listened to, and only while no hook but
//! the driver serves a call, so nothing is swapped under a call in flight.
//! From any other hook, or at any other moment, `step` applies nothing.

use std::sync::Arc;

use wasmtime::component::{Accessor, HasSelf};

use crate::bindings::turn::{self, StepOutcome};
use crate::sandbox::HookCtx;

impl turn::Host for HookCtx {}

impl<T> turn::HostWithStore<T> for HasSelf<HookCtx> {
    async fn step(accessor: &Accessor<T, Self>) -> StepOutcome {
        let (hook, services) = accessor.with(|mut access| {
            let ctx = access.get();
            (ctx.hook.name.clone(), Arc::clone(&ctx.services))
        });
        if !services.registry.between_steps(&hook) {
            return StepOutcome::Unchanged;
        }
        crate::commands::end_step(&services).await
    }
}
