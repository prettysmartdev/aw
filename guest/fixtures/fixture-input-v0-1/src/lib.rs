//! Test fixture: an input hook built against `aw:hooks@0.1.0`, as aw 0.1.0
//! released it, so it exports `next` only. It yields the messages in its
//! `messages` config (a JSON array of strings), then ends the session. Host
//! tests use it to check that components built against an earlier release
//! keep loading, and that the host answers the functions later versions
//! added (`wit.md` rule 2).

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
            "../../../wit/released/v0.1.0/aw-hooks",
            "../../../wit/released/v0.1.0/aw-host",
            "../../../wit/released/v0.1.0/aw-worlds",
        ],
        generate_all,
    });

    use super::Input;
    export!(Input);
}

use bindings::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use aw::hooks::types::{HookError, Message, Part, Role};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Input;

impl exports::aw::hooks::input::Guest for Input {
    async fn next() -> Result<Option<Message>, HookError> {
        if wasi::config::store::get("read_terminal").ok().flatten().as_deref() == Some("true") {
            return aw::host::terminal::read_line("> ".into())
                .await
                .map(|line| {
                    line.map(|text| Message {
                        role: Role::User,
                        parts: vec![Part::Text(text)],
                    })
                })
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
}
