//! Test fixture: an input hook that yields the messages in its `messages`
//! config (a JSON array of strings), then ends the session.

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

use aw::hooks::types::{HookError, Message, Part, Role};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Input;

impl exports::aw::hooks::input::Guest for Input {
    async fn next() -> Result<Option<Message>, HookError> {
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
