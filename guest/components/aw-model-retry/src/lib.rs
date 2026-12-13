//! Model middleware that tries a completion again when it failed in a way
//! that may pass: rate limits, overload and lost connections. Other failures,
//! and completions that already streamed something, are passed on as they
//! are.

use std::time::Duration;

use aw::prelude::*;
use serde::Deserialize;

/// The middleware's config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Retry {
    /// How many times to try in all.
    #[serde(default = "default_attempts")]
    #[config(default = 3)]
    attempts: u32,
    /// The wait before the second try; it doubles for each try after that.
    #[serde(default = "default_delay_ms")]
    #[config(default = 1000)]
    delay_ms: u64,
}

fn default_attempts() -> u32 {
    3
}

fn default_delay_ms() -> u64 {
    1000
}

#[aw::hook]
impl Model for Retry {
    async fn complete(&self, req: Request, next: &Next<Self>) -> aw::Result<Events> {
        let mut attempt = 1;
        loop {
            let mut events = next.complete(req.clone()).await;
            let error = match events.peek().await {
                Some(ModelEvent::Error(error)) if error.is_retryable() && attempt < self.attempts => error.clone(),
                _ => return Ok(events),
            };
            let delay = Duration::from_millis(self.delay_ms.saturating_mul(1 << (attempt - 1).min(16)));
            aw::log!(info, { "attempt": attempt + 1, "of": self.attempts }, "retrying in {}ms after: {error}", delay.as_millis());
            aw::sleep(delay).await;
            attempt += 1;
        }
    }
}
