//! Test fixture: a gate middleware that answers with its `decision` config
//! (`allow`, `deny` or `pass`, the default) and passes down on `pass`.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/gate-middleware",
        path: ["../../../wit/deps/config.wit", "../../../wit/aw-hooks", "../../../wit/aw-host", "../../../wit/aw-worlds"],
        generate_all,
    });

    use super::Gate;
    export!(Gate);
}

use bindings::*;

use aw::hooks::gate;
use aw::hooks::types::{Decision, HookError, ToolCall};

struct Gate;

impl exports::aw::hooks::gate::Guest for Gate {
    async fn check(call: ToolCall) -> Result<Decision, HookError> {
        let decision = wasi::config::store::get("decision").ok().flatten();
        match decision.as_deref() {
            Some("allow") => Ok(Decision::Allow(call)),
            Some("deny") => Ok(Decision::Deny("the fixture gate denies every call".to_string())),
            _ => gate::check(call).await,
        }
    }
}
