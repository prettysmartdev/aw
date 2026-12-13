//! The default gate: asks the user before each tool call, with one keypress:
//! yes, no, or always for that tool for the rest of the session. Enter takes
//! no. Tools named in the `allow` config run without asking:
//!
//! ```toml
//! [[hook]]
//! name = "gate"
//! kind = "gate"
//! path = "components/aw_gate_ask.wasm"
//! config = { allow = ["read_file", "list_dir"] }
//! ```

use std::collections::BTreeSet;

use aw::prelude::*;
use aw::{State, prompt};
use serde::Deserialize;

/// The tools the user allowed for the rest of the session, in this hook's
/// own state, which no other hook can read or change.
const ALWAYS: State<BTreeSet<String>> = State::new("always");

/// The gate's config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Ask {
    /// Tools that run without asking.
    #[serde(default)]
    allow: BTreeSet<String>,
}

#[aw::hook]
impl Gate for Ask {
    async fn check(&self, request: CheckRequest) -> aw::Result<Decision> {
        let call = request.call;
        if self.allow.contains(&call.name) || ALWAYS.get()?.is_some_and(|tools| tools.contains(&call.name)) {
            return Ok(Decision::Allow(call));
        }
        let question = match call.summary() {
            Some(summary) => format!("Allow {} {summary}?", call.name),
            None => format!("Allow {}?", call.name),
        };
        let mut question = Question::new(question)
            .choice("y", "yes")
            .choice("n", "no")
            .choice("a", "always this session")
            .default_choice("n");
        if let Some(origin) = request.origin {
            question = question.source(origin);
        }
        let answer = prompt::ask(question).await?;
        match answer.as_str() {
            "y" => Ok(Decision::Allow(call)),
            "a" => {
                ALWAYS.update(|tools| {
                    tools.insert(call.name.clone());
                })?;
                Ok(Decision::Allow(call))
            }
            _ => Ok(Decision::Deny("the user said no".to_string())),
        }
    }
}
