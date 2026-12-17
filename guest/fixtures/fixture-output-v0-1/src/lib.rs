//! An output hook built against the frozen aw:hooks@0.1.0 contract.
//! Records tool activity in the `events` state key and passes events down.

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
            "../../../wit/released/v0.1.0/aw-hooks",
            "../../../wit/released/v0.1.0/aw-host",
            "../../../wit/released/v0.1.0/aw-worlds",
        ],
        generate_all,
    });

    use super::Output;
    export!(Output);
}

use bindings::*;

use aw::hooks::output;
use aw::hooks::types::{Event, HookError, ModelEvent, ToolActivity};
use aw::host::state;
use wit_bindgen::StreamReader;

struct Output;

impl exports::aw::hooks::output::Guest for Output {
    async fn render(events: StreamReader<ModelEvent>) -> Result<(), HookError> {
        output::render(events).await
    }

    async fn notify(event: Event) -> Result<(), HookError> {
        if let Event::Tool(activity) = &event {
            let line = match activity {
                ToolActivity::Started(call) => format!("started {}", call.name),
                ToolActivity::Finished(run) => format!("finished {}", run.call.name),
                ToolActivity::Refused(refusal) => format!("refused {}: {}", refusal.call.name, refusal.reason),
            };
            let mut events = state::get("events").ok().flatten().unwrap_or_default();
            if !events.is_empty() {
                events.push(b'\n');
            }
            events.extend_from_slice(line.as_bytes());
            let _ = state::set("events", &events);
        }
        output::notify(event).await
    }
}
