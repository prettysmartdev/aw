---
name: aw-tools-hooks
description: "Writes aw tools hooks in Rust with aw-sdk: tools the model can call, each a method with a JSON-schema argument type, and tools middleware that filters or wraps another hook's tools. Use when creating or changing an aw component of kind `tools`, or when asked to give an aw agent a new tool."
---

# aw tools hooks

A tools hook offers tools (`list`) and runs calls to them (`call`). The driver lists the head of the tools stack for every request and sends each call the model makes, after the gate allows it, down the stack until a hook handles it. A call no hook handles reaches the end of the stack, which fails it with `aw::Error::InvalidInput`; the driver tells the model.

## A tools hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use std::convert::Infallible;

/// Greets people. Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct Greeter {}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Name {
    /// Who to greet.
    name: String,
}

#[aw::tools]
impl Greeter {
    /// Greets someone by name.
    async fn greet(&self, args: Name) -> Result<String, Infallible> {
        Ok(format!("Hello, {}!", args.name))
    }
}
```

`#[aw::tools]` makes each method a tool: the doc comment is the description, the argument type's `schemars` schema the input schema (field doc comments describe fields). `Ok` is the result the model sees; `Err` is a failed result it can recover from. Calls to other tools pass down the stack. Add `schemars = "1"` to the dependencies.

## Effects

Declare whether a call can be repeated with `#[effect(…)]` on the method, so a hook that finds a call with an unknown outcome (one that was running when aw was killed) knows whether to run it again:

```rust
#[derive(serde::Deserialize)]
struct Readme {}

#[aw::tools(permissions(fs = [{ mode = "ro" }]))]
impl Readme {
    /// Reads the project's README.
    #[effect(pure)]
    fn readme(&self) -> Result<String, String> {
        let dirs = aw::fs::granted_dirs();
        let dir = dirs.first().ok_or("no directory is granted")?;
        std::fs::read_to_string(format!("{dir}/README.md")).map_err(|error| error.to_string())
    }
}
```

- `pure`: the call only reads. `idempotent`: it changes something, and repeating it with the same arguments changes nothing more, such as writing a whole file. `once`: repeating it may do its work twice, such as sending a message or running a command. Any other word is a compile error.
- Without the attribute a tool counts as `once`. When in doubt, choose `once`; judge by the worst the tool can do with any arguments.
- For a spec built by hand, `ToolSpec::new::<Args>(name, description).with_effect(aw::Effect::Idempotent)`; `spec.effect()` reads it. It is the key `aw.effect` of the spec's `ext`, so middleware that rebuilds a spec must keep `ext`.
- An effect is information, never a grant: it changes no permission, and the gates judge the call as any other.

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it. aw gated the call before it reached you: passing it on unchanged is not gated again, but a call you change or make yourself (a code-mode tool that runs others) goes through the gates with this hook as `origin`, and returns `Err(aw::Error::Denied(reason))` when they refuse it.

```rust
use aw::prelude::*;

/// Hides some of the next hooks' tools from the model.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Hide {
    hidden: Vec<String>,
}

#[aw::hook]
impl aw::Tools for Hide {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let mut tools = next.list().await?;
        tools.retain(|tool| !self.hidden.contains(&tool.name));
        Ok(tools)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        if self.hidden.contains(&call.name) {
            return Ok(ToolResult::error(&call.id, format!("there is no tool named `{}`", call.name)));
        }
        next.call(call).await
    }
}
```

To change or hide what the hooks below report while a call runs, pass the call on with `next.call_with(call, filter)` instead of `next.call(call)`: `filter` gets each `ToolProgress` item in order and returns it, changed or not, or `None` to drop it. `next.call` forwards every item unchanged. A middleware that redacts results must redact live output too:

```rust
use aw::prelude::*;

/// Passes calls down, hiding the output the tools below print while they run.
#[derive(serde::Deserialize)]
struct Quiet {}

#[aw::hook]
impl aw::Tools for Quiet {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        next.list().await
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        next.call_with(call, |mut item| {
            item.output.clear();
            Some(item)
        })
        .await
    }
}
```

## Reporting progress

A tool that runs for more than a second should report progress, so the chat shows it working instead of looking hung. Add a last parameter `progress: aw::Progress` to a `#[aw::tools]` method (after the arguments; it is not in the schema), or take `call.progress()` in a hand-written `Tools::call`:

```rust
use aw::process::Command;
use aw::{Deadline, OutputStream, Progress};

#[derive(serde::Deserialize)]
struct Tests {}

#[aw::tools(permissions(process = ["cargo"], fs = [{ mode = "rw" }]))]
impl Tests {
    /// Runs the crate's tests and returns their output.
    async fn test(&self, progress: Progress) -> Result<String, String> {
        let mut child = Command::new("cargo").arg("test").spawn().map_err(|error| error.to_string())?;
        let limit = child.time_limit();
        progress.deadline(Deadline::new(limit, limit));
        progress.status("running tests");
        let mut out = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            while let Some(line) = stdout.line().await {
                progress.output(OutputStream::Stdout, format!("{line}\n"));
                out.push_str(&line);
                out.push('\n');
            }
        }
        let status = child.wait().await;
        if status.success() { Ok(out) } else { Err(format!("{status}\n{out}")) }
    }
}
```

- `output(OutputStream::Stdout | Stderr, text)`: output as it arrives, with its line endings; the chat shows the latest lines under the call. `status(text)`: a few words, such as `12/40 tests`. `done(fraction)`: 0.0 to 1.0, clamped, NaN ignored. `deadline(Deadline::new(left_ms, limit_ms))`: when the call will be killed; a program's limit is `child.time_limit()`. Send the deadline first, right after spawning.
- The methods are synchronous, return nothing and never fail. A report nobody reads (a call made with `ToolCall::new`, or after the call returned) is dropped, so a tool works the same with or without a reader.
- Progress goes only to the output stack; the model sees only the result. Keep the result the same as it would be without progress.
- Send output as it comes, not at the end. aw cuts each item to 16 KiB and the driver sends at most one item per call every 100 ms, joining what came in between, so many small reports cost little.
- Give each tool a name no other hook of the agent uses. aw lists every tools hook's tools when a session starts and after a reload, and refuses to start when two hooks of one stack offer the same name (AW0154). When the name is the user's to choose, make it a config field. A hook that starts to offer another hook's tool name later has that tool left out, with a warning.
- Ctrl-C cancels the call: the SDK drops the method's future, with every `Child` it holds, which kills those programs; aw kills any the call still holds 250 ms later. Do not catch or delay it.

## Kind-specific guidance

- A middleware that must see every call of the stack asks to stand first in it with `#[aw::hook(outermost)]` on its `impl aw::Tools` (`#[aw::tools]` does not take it). It moves nothing: `aw check` warns when a manifest puts another hook above it.
- Name tools `snake_case`, describe them in one sentence the model can act on, and make every argument field's doc comment say what a valid value is.
- Files: request `fs = [{ mode = "rw" }]`, without a `guest` path, so the hook sees the granted directory at its host path, the one the shell uses; inside the component `std::fs` works under the granted paths, and `aw::fs::granted_dirs()` lists them. Resolve relative paths against the first one, apply `.` and `..` with `aw::fs::normalize(path)` (it works on the text alone, follows no symbolic link and checks no grant: aw enforces the grants), report absolute paths, and refuse `..` escapes.
- Return failures the model can fix (bad path, missing file) as `Err` text, not `aw::Error`; keep `aw::Error` for failures of the hook itself.
- Programs: request `process = ["git"]` and start them with `aw::process::Command::new("git").args(["status"]).output().await`. Only exactly granted programs start, with no shell, under the hook's call deadline; an ungranted one is `ProcessError::NotAllowed`. `Child` gives streamed `stdout`, `stderr` and `stdin` instead.
- For a short outcome next to the call (an exit code), implement `aw::Tools` by hand and return a result with a status, `ToolResult::error(&call.id, text).with_status("exit 1")`. Output hooks show it beside the call; the model never sees it.
- A result's content is a list of parts: `ToolResult::ok(id, text)` makes one text part; `ToolResult::new(id, parts)` takes `ResultPart::Text`, `ResultPart::Blob` (an image the model can see) and `ResultPart::Custom`. Pass calls to tools that are not yours to `next.call(call)`; the end of the stack refuses them.
- Changing the agent itself: request `#[aw::hook(permissions(manifest))]` (manifest `permissions = { manifest = true }`) and call `aw::manifest::apply(&[Edit::set_config("llm", "model", "claude-sonnet-5-5")]).await`. Edits (`Edit::add_hook(toml).at(Position::First)`, `remove_hook`, `set_config`, `unset_config`, `set_permissions`, `set_limits`, `move_hook`, `bind`) are written with comments kept and queued for the next boundary that can apply the batch; `preview` changes nothing; `undo` restores the last batch; `aw::manifest::available()` lists aw's published components (`source`, the `entry` line naming it, `kinds`, `description`, `grants`, and the `config` keys each reads) to add by name; `aw::manifest::reference()` lists every key of a `[[hook]]` table, every grant and every limit (`key`, `takes`, `default`, `example`, `doc`), for telling the model what `set_permissions` and `set_limits` take; an edit whose config the component cannot read, at any depth, or with a secret reference that is malformed or where the component takes none, is refused (`ManifestError::Invalid`, AW0146 to AW0151) with how to write it. aw asks the user when a batch widens and refuses it without a chat (`ManifestError::NeedsApproval`); a hook can never edit its own entry or any entry holding `manifest` (`ManifestError::Denied`), and a file changed on disk is `ManifestError::Conflict`. Report the class and the timing from `summary.applies` to the model. For `NextStep`, say `It takes effect when the current driver allows, or next turn.` For `NextTurn`, say `It takes effect at the next turn.` For `Restart`, say `aw must restart to load it.` `guest/components/aw-tools-manifest` is the reference.
- Suggesting the user's next message: request `#[aw::tools(permissions(suggest))]` (manifest `permissions = { suggest = true }`, separate from `terminal`) and call `aw::terminal::suggest("run the tests again")?` after a call whose follow-up is obvious. The next input line shows it dim, marked `⇥ tab`; it is sent only if the user takes it with Tab and presses Enter. aw keeps one plain line of at most 200 characters, the last suggestion wins, and it does nothing in a one-shot run.
- Tools never run unless a gate allows the call; do not ask the user yourself.

## Build, test and add

```sh
aw new --kind tools [--middleware] my-tools   # crate, test case and manifest entry
cd my-tools && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_tools.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and type every field exactly, since aw checks inside it: `Vec<T>` for a list, `BTreeMap<String, T>` for a table of any names, a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` for a table of fixed keys, a unit enum deriving `aw::ConfigShape` for fixed words. Put secrets in `aw::Secret<String>`, at any depth (configured as `{ env = "NAME" }`, optionally with `format = "Bearer {}"`); a reference anywhere else is refused, and a `serde_json::Value` takes none unless the field says `#[config(secrets)]`. aw then refuses a config the component cannot read before the hook starts, at any depth (AW0146 to AW0151).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- `http` may be a pattern (`"*.example.com:443"`, `"*:443"`), but a pattern never reaches an IP address, `localhost` or a name that resolves to a private address: those need the host granted by name. Plain HTTP needs `schemes = ["http"]`. `http` is the only scheme to grant, and aw enforces it. Read `file:` URLs with `std::fs`, so `fs` grants bound them; `data:` URLs need no grant.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
