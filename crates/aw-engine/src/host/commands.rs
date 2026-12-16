//! `aw:host/commands`: the session's slash-command registry, for the input
//! hook to dispatch the lines the user types.

use wasmtime::component::{Accessor, HasSelf};

use crate::bindings::commands::{self, CommandInfo, Error};
use crate::bindings::terminal::Error as TerminalError;
use crate::bindings::types::Outcome;
use crate::commands::CommandError;
use crate::sandbox::HookCtx;

use super::terminal::terminal_of;

impl commands::Host for HookCtx {}

/// `list` needs no grant: it shows nothing of the user's. `run` acts for
/// the user at the terminal, so it needs `terminal = true`, like reading
/// the line it runs.
impl<T> commands::HostWithStore<T> for HasSelf<HookCtx> {
    async fn list(accessor: &Accessor<T, Self>) -> Vec<CommandInfo> {
        let (hook, services) = accessor.with(|mut access| {
            let ctx = access.get();
            (ctx.hook.name.clone(), std::sync::Arc::clone(&ctx.services))
        });
        let _call = services.registry.boundary.calls.read().await;
        services
            .registry
            .list(&hook)
            .await
            .into_iter()
            .map(|command| CommandInfo {
                name: command.name,
                summary: command.summary,
                args_hint: command.args_hint,
                source: command.source,
            })
            .collect()
    }

    async fn run(accessor: &Accessor<T, Self>, line: String) -> Result<Option<Outcome>, Error> {
        let (_, hook, services) = terminal_of(accessor).map_err(|error| match error {
            TerminalError::Io(message) => Error::Denied(message),
            other => Error::Denied(format!("{other:?}")),
        })?;
        let _call = services.registry.boundary.calls.read().await;
        match services.registry.run(&line, &hook.name, &services.events).await {
            Ok(outcome) => Ok(outcome),
            Err(CommandError::Unknown(name)) => Err(Error::Unknown(name)),
            Err(CommandError::Failed(message)) => Err(Error::Failed(message)),
        }
    }
}
