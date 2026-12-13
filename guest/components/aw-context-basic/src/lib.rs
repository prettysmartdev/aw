//! The default context hook: puts the system prompt in front of the
//! conversation.

use aw::prelude::*;
use serde::Deserialize;

const DEFAULT_SYSTEM: &str = "You are a helpful assistant working in the user's terminal through aw. \
Answer concisely. Use the tools you are offered when they help, and say what you changed.";

/// The context hook's config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Basic {
    /// The system prompt.
    #[serde(default = "default_system")]
    #[config(default_doc = "a short prompt for a concise assistant in the terminal that uses its tools")]
    system: String,
    /// The most tokens a completion may generate, passed to the model as
    /// the `max-tokens` parameter.
    max_tokens: Option<u32>,
}

fn default_system() -> String {
    DEFAULT_SYSTEM.to_string()
}

#[aw::hook]
impl Context for Basic {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        if !self.system.trim().is_empty() {
            req.system.insert(0, self.system.clone());
        }
        if let Some(max_tokens) = self.max_tokens {
            req.params.push(("max-tokens".to_string(), max_tokens.to_string()));
        }
        Ok(req)
    }
}
