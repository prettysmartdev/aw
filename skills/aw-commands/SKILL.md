---
name: aw-commands
description: "Adds flags, settings and slash commands to aw hooks in Rust with aw-sdk: `#[derive(aw::Settings)]` for config keys users change with `--flag`, `/command` or `/set`, and `#[aw::commands]` for commands that run code, such as `/compact` or a command that sends a prompt. Use when an aw component should offer a flag or a `/` command, of any kind."
---

# aw settings and slash commands

Any hook can add flags and slash commands to `aw` without host code. There are two ways:

- A **setting** is a config field the user may change: with a flag (`aw --tone pirate`), and, if it may change at run time, with a command (`/tone pirate`) or `/set <hook>.tone pirate`. Declare it with `#[derive(aw::Settings)]`; aw does the rest, including a picker when the command has no value, or, for a `bool` setting, switching it on or off.
- A **command** runs code in the hook: methods of an `#[aw::commands]` impl.

## Settings

```rust
use aw::prelude::*;

/// Adds a tone to every system prompt.
#[derive(serde::Deserialize, aw::Settings)]
#[serde(deny_unknown_fields)]
struct Tone {
    /// The tone the agent answers in.
    #[setting(flag, runtime, command, one_of = ["plain", "pirate"], default = "plain")]
    #[serde(default = "plain")]
    tone: String,
}

fn plain() -> String {
    "plain".to_string()
}

#[aw::hook]
impl aw::Context for Tone {
    async fn prepare(&self, mut req: Request, next: &Next<Self>) -> aw::Result<Request> {
        req.system.push(format!("Answer in a {} tone.", self.tone));
        next.prepare(req).await
    }
}
```

`#[setting(…)]` marks:

| Mark | Means |
|---|---|
| `flag`, `flag = "name"` | `--<key>` (with `_` as `-`), or `--name`, on `aw` and `aw run` |
| `runtime` | may change while the session runs |
| `command`, `command = "name"` | `/<key>` or `/name` changes it; needs `runtime` |
| `one_of = ["a", "b"]` | takes only these words |
| `values = ["a", "b"]`, `values = models` | what the picker offers; `models` is the hook's own `models()` |
| `json` | a JSON value, for a list, map, nested struct or `serde_json::Value` field; checked against the field's config type at every depth (AW0138) |
| `default = "…"` | the value when the manifest's config has none; keep it equal to the serde default |
| `doc = "…"`, `key = "…"` | the help line (else the doc comment) and the config key (else the serde name) |

- The type comes from the field: `String`, `bool`, integers, floats, or `Option` of one. Other types need `one_of` or `json`.
- A field that takes a secret anywhere can never be a setting: the derive refuses `aw::Secret<T>` fields, aw refuses a setting on a key that takes secrets (AW0320), and refuses any flag or `/set` value with an `env` key at any depth (AW0139).
- A changed setting applies at the next turn. Drivers read their run-time settings with `aw::config::<Self>()` at the start of each turn. For other hooks, aw makes a new instance from the new config. Read that config through `&self` and keep what must survive in `aw::State<T>`. If the new instance cannot start, the old one keeps running.
- The manifest may hide, rename or lock a setting (`settings.<key> = { flag = false, runtime = false, command = "e" }`) but never make it change at run time if you did not mark it `runtime`.

## Commands

```rust
use aw::commands::Outcome;
use aw::prelude::*;

#[derive(serde::Deserialize)]
struct Dreams {}

#[aw::commands]
impl Dreams {
    /// Asks the agent to dream about a topic.
    #[command(args = "<topic>")]
    async fn dream(&self, args: &str) -> aw::Result<Outcome> {
        if args.is_empty() {
            return Err(aw::Error::InvalidInput("say what to dream about: /dream <topic>".into()));
        }
        Ok(Outcome::submit(format!("Dream about {args}.")))
    }

    /// Picks a mood.
    async fn mood(&self, args: &str) -> aw::Result<Outcome> {
        if args.is_empty() {
            let question = Question::new("Which mood?").choice("calm", "Calm").choice("bold", "Bold");
            return Ok(Outcome::choose(question, "mood"));
        }
        Ok(Outcome::done(format!("the mood is {args}")))
    }
}
```

- Each method is `/<method name>`; its doc comment is the summary. `#[command(name = "…", summary = "…", args = "<hint>")]` overrides them. A method takes `&self` and optionally `args: &str` (the rest of the line, trimmed), may be `async`, and returns `aw::Result<Outcome>`.
- `Outcome::done(text)` shows text; `Outcome::quiet()` shows nothing; `Outcome::submit(text)` sends text to the agent as the user's turn (skills, prompts, `/dream`); `Outcome::choose(question, command)` asks, then runs `/<command> <answer key>` (pickers); `Outcome::Exit` ends the session.
- An `Err` is shown to the user as the command's failure; use the `aw::Error` variant that fits.
- The impl can sit beside `#[aw::hook]` impls of any kind, on the same type and instance; a component may also offer only commands.
- Commands known only at run time (one per file, say) can't be methods: implement `aw::Commands` yourself and export it with `aw::export_commands!(Type)`. `list` is called on every lookup, so it may change between turns; names must start with a letter and use only lowercase letters, digits, `-` and `_`. `aw-skills` offers one command per skill this way.

```rust
#[derive(serde::Deserialize)]
struct Notes {}

impl aw::Commands for Notes {
    async fn list(&self) -> aw::Result<Vec<aw::commands::CommandSpec>> {
        Ok(vec![aw::commands::CommandSpec::new("today", "Shows today's notes")])
    }
    async fn invoke(&self, name: &str, args: &str) -> aw::Result<aw::commands::Outcome> {
        Ok(aw::commands::Outcome::done(format!("/{name} {args}")))
    }
}
aw::export_commands!(Notes);
```
- Commands run between turns, in the hook's own instance, with only its own grants. A name another hook also offers is typed `/<hook>:<name>` unless the manifest's `[aw.aliases]` gives it to one; aw's own `/set`, `/reload` and setting commands cannot be shadowed.

## Test

`aw test` case files run commands through the session's registry, the way the input hook does, and record what each returns:

```toml
[[call]]
command = "/dream sheep"

[[call]]
commands = true   # list every command, as /help does
```

`aw inspect <file.wasm>` shows the settings and whether the component exports commands; `aw check` shows each hook's settings, their values and flags. `aw --help` lists the manifest's flags under "From your manifest".
