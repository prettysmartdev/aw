//! Test fixture: a third-party context middleware that adds a setting, its
//! flag and command, and slash commands of its own, with nothing but
//! `#[derive(aw::Settings)]` and `#[aw::commands]`.
//!
//! Unlike the other fixtures it is built with aw-sdk, on purpose: it tests
//! what those macros declare and export, end to end. Each request gets
//! `tone: <tone>` and `turn: <n>` in its system prompt; `n` counts the
//! requests this hook prepared in the session, in its state, so it shows
//! that state outlives a re-created instance.
//!
//! A `bool` setting, `whisper`, adds `whisper` to the system prompt when on;
//! `/whisper` alone toggles it. With `suggest` in its config it suggests
//! that text as the user's next message whenever it prepares a request,
//! which needs the `suggest` grant.
//!
//! - `/dream <topic>` sends `Dream about <topic>.` to the agent;
//! - `/mood` asks which mood, then runs `/mood <answer>`, which says it;
//! - `/hint <text>` suggests `<text>` as the user's next message;
//! - `/broken` fails.

use aw::commands::Outcome;
use aw::prelude::*;

/// How many requests the hook prepared.
const TURNS: aw::State<u32> = aw::State::new("turns");

/// The hook's config.
#[derive(serde::Deserialize, aw::Settings)]
#[serde(deny_unknown_fields)]
struct Tone {
    /// The tone the agent answers in.
    #[setting(flag, runtime, command, one_of = ["plain", "pirate"], default = "plain")]
    #[serde(default = "plain")]
    tone: String,
    /// Whether the agent whispers.
    #[setting(runtime, command, default = false)]
    #[serde(default)]
    whisper: bool,
    /// What to suggest as the next message after each request.
    #[serde(default)]
    suggest: Option<String>,
}

fn plain() -> String {
    "plain".to_string()
}

#[aw::hook(permissions(suggest))]
impl Context for Tone {
    async fn prepare(&self, mut req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let turn = TURNS.get()?.unwrap_or_default() + 1;
        TURNS.set(&turn)?;
        req.system.push(format!("tone: {}", self.tone));
        if self.whisper {
            req.system.push("whisper".to_string());
        }
        req.system.push(format!("turn: {turn}"));
        if let Some(text) = &self.suggest {
            // Refused without the grant; the host reports that once.
            let _ = aw::terminal::suggest(text);
        }
        next.prepare(req).await
    }
}

#[aw::commands]
impl Tone {
    /// Asks the agent to dream about a topic.
    #[command(args = "<topic>")]
    async fn dream(&self, args: &str) -> aw::Result<Outcome> {
        if args.is_empty() {
            return Err(aw::Error::InvalidInput(
                "say what to dream about: /dream <topic>".to_string(),
            ));
        }
        Ok(Outcome::submit(format!("Dream about {args}.")))
    }

    /// Picks a mood.
    #[command(args = "[<mood>]")]
    async fn mood(&self, args: &str) -> aw::Result<Outcome> {
        if args.is_empty() {
            let question = Question::new("Which mood?")
                .choice("calm", "Calm")
                .choice("bold", "Bold")
                .choice("sleepy", "Sleepy")
                .default_choice("calm");
            return Ok(Outcome::choose(question, "mood"));
        }
        Ok(Outcome::done(format!("the mood is {args}")))
    }

    /// Suggests the user's next message.
    #[command(args = "<text>")]
    fn hint(&self, args: &str) -> aw::Result<Outcome> {
        aw::terminal::suggest(args)?;
        Ok(Outcome::quiet())
    }

    /// Always fails.
    fn broken(&self) -> aw::Result<Outcome> {
        Err(aw::Error::Backend("it is broken".to_string()))
    }
}
