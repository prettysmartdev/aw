//! Test fixture: an output hook that reads every event and shows nothing.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/output",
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

    use super::Output;
    export!(Output);
}

use bindings::*;

use aw::hooks::types::{Event, HookError, ModelEvent};
use wit_bindgen::StreamReader;

struct Output;

impl exports::aw::hooks::output::Guest for Output {
    async fn render(mut events: StreamReader<ModelEvent>) -> Result<(), HookError> {
        while events.next().await.is_some() {}
        Ok(())
    }

    async fn notify(_event: Event) -> Result<(), HookError> {
        Ok(())
    }
}
