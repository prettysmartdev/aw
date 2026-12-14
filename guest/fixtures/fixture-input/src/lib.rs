//! Test fixture: an input hook that yields the messages in its `messages`
//! config (a JSON array of strings), then ends the session.
//!
//! Its `queue` config says how it answers `take-waiting` and `waiting`:
//! `"terminal"` from the host's queue (`aw:host/terminal`), taking the
//! lines before the first slash command; `"next"` by passing them to the next
//! input hook, as middleware; left out, it doesn't queue: nothing waits and
//! `waiting` never completes.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/input",
        path: [
            "../../../wit/deps/clocks.wit",
            "../../../wit/deps/random.wit",
            "../../../wit/deps/filesystem.wit",
            "../../../wit/deps/sockets.wit",
            "../../../wit/deps/cli.wit",
            "../../../wit/deps/http.wit",
            "../../../wit/deps/config.wit",
            "../../../wit/aw-hooks",
            "../../../wit/aw-host",
            "../../../wit/aw-worlds",
        ],
        generate_all,
    });

    use super::Input;
    export!(Input);
}

use bindings::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use aw::hooks::input;
use aw::hooks::types::{HookError, Message, Part, Role};
use aw::host::terminal;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Input;

impl exports::aw::hooks::input::Guest for Input {
    async fn next() -> Result<Option<Message>, HookError> {
        if wasi::config::store::get("read_terminal").ok().flatten().as_deref() == Some("true") {
            return terminal::read_line("> ".into())
                .await
                .map(|line| line.map(user))
                .map_err(|error| HookError::Backend(format!("{error:?}")));
        }
        let messages: Vec<String> = match wasi::config::store::get("messages") {
            Ok(Some(json)) => {
                serde_json::from_str(&json).map_err(|error| HookError::InvalidInput(error.to_string()))?
            }
            _ => Vec::new(),
        };
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        Ok(messages.get(index).map(|text| Message {
            role: Role::User,
            parts: vec![Part::Text(text.clone())],
        }))
    }

    async fn take_waiting() -> Result<Vec<Message>, HookError> {
        match queue().as_deref() {
            Some("terminal") => {
                let plain = terminal::queued()
                    .iter()
                    .take_while(|line| !line.trim_start().starts_with('/'))
                    .count();
                let taken = terminal::take_queued(u32::try_from(plain).unwrap_or(u32::MAX));
                Ok(taken.into_iter().map(user).collect())
            }
            Some("next") => input::take_waiting().await,
            _ => Ok(Vec::new()),
        }
    }

    async fn waiting() -> Result<(), HookError> {
        match queue().as_deref() {
            Some("terminal") => loop {
                let lines = terminal::queued();
                if let Some(first) = lines.first() {
                    if !first.trim_start().starts_with('/') {
                        return Ok(());
                    }
                    std::future::pending::<()>().await;
                }
                terminal::line_queued().await;
            },
            Some("next") => input::waiting().await,
            _ => std::future::pending().await,
        }
    }
}

/// The `queue` config.
fn queue() -> Option<String> {
    wasi::config::store::get("queue").ok().flatten()
}

fn user(text: String) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(text)],
    }
}
