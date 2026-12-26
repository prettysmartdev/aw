# Writing a hook

A hook is a WebAssembly component that implements one step of the agent loop: reading input, preparing the request, calling a model, offering tools, deciding on tool calls, asking the user, or showing the session and reacting to its events. You write it in Rust with `aw-sdk`, which hides the WIT bindings: one trait per hook kind and an attribute that exports it.

The crate's API documentation (`cargo doc -p aw-sdk --open` in `guest/`) has an example on every item. This page walks through the common cases.

## A new hook crate

`aw new` creates a crate with a working hook, a test case and the manifest entry that runs it:

```sh
aw new --kind gate no-rm               # a gate that ends its stack
aw new --kind model --middleware short # a model middleware that wraps the next model hook
```

Every kind can be created: `driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt` and `output`; every kind but `driver` has a middleware form. The crate pins the nightly toolchain aw's own components use, builds for `wasm32-wasip3` (`rustup target add wasm32-wasip3` once) and depends on the `aw-sdk` version released with your aw, from crates.io.

```sh
cd no-rm
aw test                                # build, then run tests/*.toml
```

The component is `target/wasm32-wasip3/release/no_rm.wasm`. Paste the entry `aw new` printed into a manifest, or add the built component with its requested permissions:

```sh
aw add target/wasm32-wasip3/release/no_rm.wasm
```

To share it, push the component to any OCI registry as an artifact with one `application/wasm` layer (`oras push ghcr.io/you/no-rm:1.0 no_rm.wasm:application/wasm`); others add it with `aw add oci://ghcr.io/you/no-rm:1.0`.

`aw inspect` shows what a component exports, imports and asks for.

## Asking for permissions

A hook declares the permissions it needs in its attribute. They are embedded in the component; they grant nothing by themselves. `aw add` offers them, `aw inspect` lists them and `aw check` names any that the manifest does not grant.

```rust ignore: the attributes only; the impl bodies are elided
#[aw::hook(permissions(http = ["api.example.com:443"], env = ["TZ"]))]
impl Model for Example { /* … */ }

#[aw::tools(permissions(fs = [{ mode = "rw" }], process = ["git"]))]
impl Files { /* … */ }
```

An `fs` request names the mode, and optionally a `guest` path the hook expects to see the directory at; `aw add` grants the directory aw runs in (`{cwd}`), with the request's `guest` if it has one. A component cannot ask for the directories given with `--add-dir`: the user adds the `{add-dir}` grant to the manifest. Leave `guest` out unless the hook needs a fixed path: without one, the hook sees the directory at its host path, so the paths it reports are the ones the user and the programs it starts use. Find the directories with `aw::fs::granted_dirs()`. A `process` request names a program on `PATH` or by absolute path, exactly as the hook starts it; a program started without a working directory runs in the hook's first granted directory, so a hook that starts programs usually asks for an `fs` grant too. An `http` request is `host:port` or a pattern such as `*.example.com:443` or `*:443`; `schemes = ["http"]` asks for plain HTTP, which no hook has without it. `terminal` asks to read and write the terminal, `suggest` to suggest the user's next message, `manifest` to change the agent's manifest. `requires = [">=0.2"]` names the aw versions the component needs; an older aw refuses it (AW0316) instead of ignoring a permission it does not know.

## The hook's value and its config

A hook is a type implementing its kind's trait. aw creates one value per component instance from the hook's `config` in the manifest, so the type is usually just its config:

```rust
use aw::prelude::*;

/// Adds a signature line to every system prompt.
#[derive(serde::Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Signature {
    /// The line added to the system prompt.
    #[serde(default = "default_line")]
    #[config(default = "Sign every answer with a haiku.")]
    line: String,
}

fn default_line() -> String {
    "Sign every answer with a haiku.".to_string()
}

#[aw::hook]
impl Context for Signature {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        req.system.push(self.line.clone());
        Ok(req)
    }
}
```

```toml
config = { line = "Answer in French." }
```

`#[derive(aw::Config)]` writes every field into the component's metadata as a config key, with its doc comment, its type, its default and whether it is required, and the type of everything inside it: list items, table values and the keys of nested structs. aw checks each hook's `config` against them, at every depth, before the hook starts: at start, at a reload and before a manifest edit is written. It refuses a key the component does not read, a value of the wrong type or a missing required key ([AW0146](08-error-reference.md#aw0146) at the top, [AW0147](08-error-reference.md#aw0147) and [AW0148](08-error-reference.md#aw0148) inside), and a secret reference anywhere the component does not take one ([AW0150](08-error-reference.md#aw0150)). `aw inspect` lists the keys, and the model reads them in `manifest_available`, so write each doc comment for someone setting the key who cannot see your code.

The derive reads what serde reads, through the `aw::ConfigShape` trait:

| Rust type | The key takes |
|---|---|
| `String`, `bool` | a string; true or false |
| `i8` … `i64`, `isize`, `u8` … `u64`, `usize`; `f32`, `f64` | a whole number; a number |
| `aw::Secret<String>` | a string or a secret, `{ env = "NAME" }` |
| `Vec<T>`, `BTreeSet<T>`, `HashSet<T>` | a list, each item what `T` takes |
| `BTreeMap<String, T>`, `HashMap<String, T>` | a table of any names to what `T` takes |
| a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` | a table of exactly its fields |
| a unit-only enum deriving `aw::ConfigShape` | one of its variants' names, as serde writes them |
| `serde_json::Value`, or a struct deriving `aw::ConfigShape` with `#[config(open)]` | any value, with no secrets in it |
| `Option<T>`, `Box<T>` | what `T` takes (an `Option` is not required) |

Any other type does not compile (`` `T` has no config type ``): derive `aw::ConfigShape` on it, or mark the field `#[config(one_of = ["a", "b"])]` for the words it is read from, or `#[config(any)]` to take any value. Every closed struct, the config itself and every nested one, refuses keys it does not read, so declare each `#[serde(deny_unknown_fields)]`; a nested struct whose extra keys are meant must say `#[config(open)]` instead, and the derive refuses a struct that says neither. Field keys follow serde's `rename` and `rename_all`, and every field of a nested struct needs a doc comment too. Generic and `#[serde(flatten)]` fields are not supported.

```rust
use std::collections::BTreeMap;

/// Calls an API on several hosts.
#[derive(serde::Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Client {
    /// Headers sent to a host, by exact host name: header names to values,
    /// each a string or a secret such as `{ env = "TOKEN", format = "Bearer {}" }`.
    #[serde(default)]
    headers: BTreeMap<String, BTreeMap<String, aw::Secret<String>>>,
    /// Limits per host.
    #[serde(default)]
    limits: BTreeMap<String, Limit>,
    /// How answers are written: `plain` or `markdown`; by default `plain`.
    style: Option<Style>,
}

#[derive(serde::Deserialize, aw::ConfigShape)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Limit {
    /// Requests per minute.
    per_minute: u32,
    /// The largest body read, in bytes; by default no limit.
    max_bytes: Option<u64>,
}

#[derive(serde::Deserialize, aw::ConfigShape)]
#[serde(rename_all = "lowercase")]
enum Style { Plain, Markdown }
```

`style` takes one of `"plain"`, `"markdown"`.

`headers` takes a table of names to a table of names to a string or a secret, so aw refuses `{ "api.example.com" = { Authorization = 1 } }` with the path `headers."api.example.com".Authorization`, and `limits` refuses a `per-minit` key, listing `per-minute` and `max-bytes`.

**Secrets.** A position takes a secret reference, `{ env = "NAME" }` or `{ env = "NAME", format = "Bearer {}" }`, only when the component says so; a reference anywhere else is refused. Type the position `aw::Secret<String>`, inside any list, map or struct: its `Debug` output is redacted, it cannot be displayed or serialised, and `expose()` gives the value where it is needed. A `String` or `Option<String>` field marked `#[config(secret)]` takes one too, without the redaction. Either way the hook receives the final text, with `format` applied: never the variable or the template. A value you read whole, such as a server definition in a format you do not own, may take references anywhere inside it with `#[config(secrets)]`: every `serde_json::Value` in the field's type then takes them (`BTreeMap<String, serde_json::Value>` with `#[config(secrets)]` is `aw-mcp`'s `mcpServers`), and with `#[config(any, secrets)]` the whole field does. A plain `serde_json::Value`, an open struct or `#[config(any)]` takes none, so a reference written there is refused rather than passed on as a table. Mark as few positions as the hook needs: each one is a place a user's secret can be sent. Once exposed into an `aw::http::Request` header or an `aw::process::Command` environment variable, a value is still not printed: the `Debug` output of both names the headers and variables and leaves out their values, the URL's query and the body. Send a secret header only over `https`, and only to the host and port it was configured for.

A default that serde takes from a function, `#[serde(default = "f")]`, must also be stated: `#[config(default = …)]` with a literal or a list of literals, or `#[config(default_doc = "…")]` in words when it is worked out at run time or is a table. The derive generates a unit test that checks the stated default equals `f()`, so `cargo test` catches them drifting apart. A bare `#[serde(default)]` is read as the type's empty value (`[]`, `{}`, `""`, `false`, `0`), except for a nested struct or enum, which needs one of the two. `#[config(doc = "…")]` and `#[config(key = "…")]` override the doc comment and the key, and `#[config(hidden)]` marks a top-level key that aw sets itself, which is checked but never offered. A component without the derive is checked only for its secret references, and a config value that fails to parse fails the hook's first call with a message naming the key.

## Several kinds in one component

A component may implement several kinds, one `#[aw::hook]` impl each: `aw-output-cli` implements `Output` and `Prompt` on one type. A manifest entry joins every stack its component exports, as one instance sharing the hook's value, so the kinds can share what they know. The entry's `kind` narrows it to some of them.

## The types

The types hooks exchange, such as `Message`, `Request`, `ToolResult` and `ModelEvent`, belong to `aw-sdk`. They are `#[non_exhaustive]`, so a later minor version can add a field or a case without breaking your hook: build them with their constructors and `with_` methods (`Request::new(messages).with_system("Be brief.")`, `ToolSpec::with_schema(name, description, schema)`, `Usage::new(input, output).with_model(model)`), read and change their public fields, and give each `match` on their enums a `_` arm.

## Middleware and `next`

Hooks of one kind stack in manifest order. Every trait method takes `next: &Next<Self>`, the hooks below this one:

- Call `next` to pass the call on, before or after changing it. The hook is then middleware.
- Leave `next` out of the method to end the stack there; `#[aw::hook]` adds the parameter for you.

```rust
use aw::prelude::*;

/// Refuses every tool call that would delete something, and lets the gates
/// below decide the rest.
#[derive(serde::Deserialize)]
struct NoDelete;

#[aw::hook]
impl Gate for NoDelete {
    async fn check(&self, request: CheckRequest, next: &Next<Self>) -> aw::Result<Decision> {
        if request.call.name.contains("delete") {
            return Ok(Decision::Deny("deleting is not allowed here".into()));
        }
        next.check(request).await
    }
}
```

A middleware sees only the calls that reach it: not those a hook above it answers itself, and only what a hook above it makes of the others. One that must see every call of its stack, such as a recorder, asks to stand first with `outermost`:

```rust
use aw::prelude::*;

/// Logs every completion the agent asks for.
#[derive(serde::Deserialize)]
struct Watch;

#[aw::hook(outermost)]
impl Model for Watch {
    async fn complete(&self, req: Request, next: &Next<Self>) -> aw::Result<Events> {
        aw::log!(info, "a completion of {} messages", req.messages.len());
        Ok(next.complete(req).await)
    }
}
```

`outermost` counts for the kind of its `impl` block, so a component of several kinds writes it on each block it means. It is a request only: aw never moves a hook, and `aw check` [warns](07-command-reference.md#output) when a manifest puts another hook above it. `#[aw::tools]` does not take it; a tools middleware implements `Tools` with `#[aw::hook(outermost)]`.

## Tools

`#[aw::tools]` on an impl block turns each method into a tool. The doc comment is the tool's description and the argument type's JSON Schema (from `schemars`) is its input schema; field doc comments describe the fields. A method returns `Result<T, E>` where both display as text: `Ok` is the result the model sees, `Err` a failed result it can recover from. Calls to tools the hook does not have go down the stack.

```rust
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize)]
struct Maths;

#[derive(Deserialize, JsonSchema)]
struct Add {
    /// The first number.
    a: i64,
    /// The second number.
    b: i64,
}

#[aw::tools]
impl Maths {
    /// Adds two numbers.
    fn add(&self, args: Add) -> Result<i64, String> {
        args.a.checked_add(args.b).ok_or_else(|| "the sum is too large".to_string())
    }

    /// Says hello.
    async fn hello(&self) -> Result<String, String> {
        Ok("hello".to_string())
    }
}
```

Add `schemars = "1"` to the crate's dependencies. A tools hook sees files only through its `fs` grants; `aw::fs::granted_dirs()` lists them, and `std::fs` works inside them. `aw::fs::normalize(path)` applies the `.` and `..` of a path without reading any file, so a message can name the path plainly; it follows no symbolic link and checks no grant, which aw enforces itself.

A hook that needs more than text back, such as a status for the tool line, implements `aw::Tools` itself: `list` returns `ToolSpec::new::<Args>(name, description)` with the specs of `next.list()`, and `call` answers its own calls with `ToolResult::ok` or `ToolResult::error` and passes the rest to `next.call`. `ToolResult::with_status("exit 101")` sets the few words output hooks show beside the call; models never see them. `guest/components/aw-tools-shell` is one. A result's content is a list of parts: `ToolResult::new(id, parts)` takes text, blobs (images the model can see, as `aw-mcp` passes on) and `custom` data. A call that reaches the end of the stack fails with `invalid-input`.

### Saying whether a call can be repeated

A tool can declare its **effect**, so that a hook which finds a call with an unknown outcome, such as one that was running when aw was killed, knows whether it can simply run again. Put `#[effect(…)]` on the method:

```rust
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;

/// Keeps one page of notes in the first granted directory.
#[derive(Deserialize)]
struct Notes {}

#[derive(Deserialize, JsonSchema)]
struct Page {
    /// The whole new text of the notes.
    text: String,
}

#[aw::tools(permissions(fs = [{ mode = "rw" }]))]
impl Notes {
    /// Reads the notes.
    #[effect(pure)]
    fn read_notes(&self) -> Result<String, String> {
        std::fs::read_to_string(self.file()?).map_err(|error| error.to_string())
    }

    /// Replaces the notes.
    #[effect(idempotent)]
    fn write_notes(&self, page: Page) -> Result<String, String> {
        std::fs::write(self.file()?, page.text).map_err(|error| error.to_string())?;
        Ok("saved".to_string())
    }
}

impl Notes {
    fn file(&self) -> Result<PathBuf, String> {
        let dir = aw::fs::granted_dirs().into_iter().next().ok_or("no directory is granted")?;
        Ok(PathBuf::from(dir).join("notes.md"))
    }
}
```

| Effect | The call | Example |
|---|---|---|
| `pure` | only reads | reading a file |
| `idempotent` | changes something, and repeating it with the same arguments changes nothing more | writing a whole file |
| `once` | may do its work twice when it is repeated | sending a message, running a command |

A tool without the attribute counts as `once`, the safe answer; any other word is a compile error. Choose by the worst the tool can do with any arguments. A spec built by hand takes `ToolSpec::with_effect(aw::Effect::Pure)`, and `ToolSpec::effect()` reads it; middleware that changes another hook's specs keeps their `ext`, which holds it (`aw.effect`).

An effect is information, never a grant. It changes no permission and no gate decision, and the default gate asks about a `pure` tool as about any other.

### Reporting progress

A tool that takes a while can say what it is doing while it runs. Give a `#[aw::tools]` method a last parameter of type `aw::Progress` (after the arguments, if it has any; it is not part of the tool's schema), or, in your own `Tools::call`, take it with `call.progress()`:

- `progress.output(OutputStream::Stdout, text)` (or `Stderr`): output as it arrives, such as a command's lines. The chat shows the latest lines under the tool's line.
- `progress.status(text)`: where the call is, in a few words, such as `12/40 tests`.
- `progress.done(fraction)`: how much is done, from 0.0 to 1.0.
- `progress.deadline(Deadline::new(left_ms, limit_ms))`: how long the call may still run before it is killed, and the whole limit. A program's limit is `child.time_limit()`, the hook's `call_timeout_ms`; the chat shows the time left during its last fifth.

```rust
use aw::process::Command;
use aw::{Deadline, OutputStream, Progress};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize)]
struct Make;

#[derive(Deserialize, JsonSchema)]
struct Target {
    /// The make target to build.
    target: String,
}

#[aw::tools(permissions(process = ["make"], fs = [{ mode = "rw" }]))]
impl Make {
    /// Builds a make target and returns its output.
    async fn make(&self, args: Target, progress: Progress) -> Result<String, String> {
        let mut child = Command::new("make").arg(args.target).spawn().map_err(|error| error.to_string())?;
        let limit = child.time_limit();
        progress.deadline(Deadline::new(limit, limit));
        let mut log = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            while let Some(line) = stdout.line().await {
                progress.output(OutputStream::Stdout, format!("{line}\n"));
                log.push_str(&line);
                log.push('\n');
            }
        }
        let status = child.wait().await;
        if status.success() { Ok(log) } else { Err(format!("{status}\n{log}")) }
    }
}
```

Reporting never blocks and never fails: the calls return nothing, and a report nobody reads (a call made with `ToolCall::new`, one whose caller discards progress, or after the call has returned) is dropped. Only the result reaches the model; progress goes to the output stack and is never part of the conversation. Send output as text, and send it as it comes rather than all at the end. aw cuts each item to 16 KiB on its way up, and a driver built with `aw::driver::run_tool`, as the default one is, sends the output stack at most one item per call every 100 ms, joining what came in between.

If the caller stops waiting, because the user pressed Ctrl-C, the SDK drops the call's work: the future running your method is dropped, with every `Child` it holds, which kills those programs. A hook that does not end the call within 250 ms has the programs it started during the call killed by aw.

A tools middleware's `next.call(call)` passes the progress of the hooks below up to its own caller unchanged. To change or hide it, use `next.call_with(call, filter)`: `filter` gets each `ToolProgress` item in order and returns the item to pass on, changed or not, or `None` to drop it. A middleware that redacts results should redact their live output too:

```rust
use aw::prelude::*;

/// Hides what the tools below print while they run.
#[derive(serde::Deserialize)]
struct Quiet;

#[aw::hook]
impl Tools for Quiet {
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

## Starting programs

`aw::process::Command` starts a program the hook is granted in `permissions.process`, with arguments passed as they are and no shell:

```rust
use aw::process::Command;

/// The changes in the working tree, as `git status` lists them.
async fn changes() -> aw::Result<String> {
    let output = Command::new("git").args(["status", "--short"]).output().await?;
    if !output.status.success() {
        return Err(aw::Error::Backend(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
```

Without `cwd(dir)` the program runs in the hook's first granted directory; a `cwd` must be inside a granted directory, as the hook sees it. A directory granted without `guest` has the same path for the hook and the program.

`spawn()` returns a `Child` whose `stdin`, `stdout` and `stderr` are written and read as the program runs (`stdout.line().await` reads a line), for programs the hook talks to, like an MCP server. The program sees only the variables of the hook's `env` grant and those set with `env(name, value)`. `wait()` waits at most the hook's `call_timeout_ms`, then kills the program and returns `ExitStatus::TimedOut`; a `Child` that is dropped kills its program. Killing a program also kills the programs it started. A program that ends by itself leaves those running, and its `stdout` and `stderr` end with what was written by then. Read the output while waiting, as `output()` does, or a program that fills its output pipe never ends.

## State, logs and the conversation

- `aw::State<T>` stores a typed value in the hook's own state, which outlives any one component instance: `const SEEN: aw::State<u32> = aw::State::new("seen");`, then `SEEN.get()`, `SEEN.set(&3)` or `SEEN.update(|n| *n += 1)`. Keys belong to the hook, so no other hook reads or changes them. Values are JSON.
- `aw::log!(info, "read {path}")` writes to the session log; fields go before the message: `aw::log!(warn, { "attempt": 2 }, "retrying")`. A record keeps at most 16 KiB of message and of fields, and aw writes at most 200 records a second from one instance: it drops the rest and logs how many, so log what matters, not every item of a loop.
- `aw::Conversation::load()` reads the conversation so far, `Conversation::length()` counts it and `Conversation::tail(n)` reads the last `n` messages. The driver adds messages with `Conversation::append`; `Conversation::replace` swaps them all, as compaction does. Any hook but the driver needs `#[aw::hook(permissions(conversation = "write"))]` and the manifest grant to write.

## The terminal and status lines

- `aw::terminal::set_live(&lines)` replaces this hook's live lines, pinned below scrolling output and above input and status lines. The host wraps them, hides them during questions, and draws nothing without a terminal. It retains styling but removes other controls; an empty slice clears the lines. It needs the `terminal` grant.
- Reading and writing the terminal needs `#[aw::hook(permissions(terminal))]` and `permissions = { terminal = true }` in the manifest, as the default `input` and `ui` hooks have; without it each call fails with `TerminalError::Io` and aw shows AW0223 once. `aw::terminal::info()` and Ctrl-C need no grant. Written text keeps colours and styling, `\r` and erase-line; aw removes every other control character and escape sequence. `aw::terminal::Style` writes exactly what aw keeps: `Style::from(aw::terminal::info().output)` styles text for `write` (`.bold`, `.dim`, `.red`, `.green`, `.yellow`, `.cyan`, or `.paint(Sgr::…, text)`) and leaves it plain when the stream has no colour, and `aw::terminal::CLEAR_LINE` redraws the current line.
- `aw::terminal::read_line(prompt)` returns the line as the user typed it, slash commands included, or `None` at Ctrl-D or the end of a one-shot input. The input hook dispatches slash commands; the default one handles `/help` and `/quit`. Only a hook that joins `input` reads the user's next message this way: the message the chat starts with (`--message`), the messages queued during a turn, a suggestion and a one-shot prompt go to it alone. In any other hook `read_line` is a question, answered only by a line the user types for it, and it fails when nobody is at the terminal. aw keeps at most 16 KiB of a prompt, and an instance can have 32 reads waiting at once; one more fails with `TerminalError::Io`.
- `aw::terminal::read_key()` returns an `aw::terminal::Key`: `Char(c)`, `Enter`, `Escape`, `Tab`, `Up`, `Down`, `Left`, `Right`, or `Named(name)` for `backspace`, `delete`, `home`, `end`, `page-up`, `page-down`, `back-tab`, `insert` and `f1` to `f12` (`key.is_named("page-up")`). `Key` is `#[non_exhaustive]`, so a `match` needs a `_` arm.
- `aw::terminal::suggest(text)` suggests the user's next message: the next line read shows it dim, marked `⇥ tab`, and it becomes input only if the user takes it with Tab and sends it. The last suggestion before that line wins. It needs `permissions(suggest)` and `permissions = { suggest = true }`, not `terminal`; without it, it fails with `TerminalError::Io` and aw shows AW0237 once. aw keeps plain text, the first line, at most 200 characters, and ignores it when the user is not chatting. A tools hook might suggest the obvious follow-up after a call: `aw::terminal::suggest("run the tests again")?`.
- `aw::terminal::set_live(&lines)` draws the hook's live lines directly under the cursor's line, such as the latest output of a running tool, and redraws them around everything else written; `set_live(&[])` removes them. It needs the `terminal` grant, as writing does. aw keeps colours and styling only, at most 20 lines of at most 4 KiB, each wrapped to the terminal's width, removes them at the end of every turn and draws nothing outside a chat or when stderr is not a terminal. An output hook learns of a running call's progress as `Event::Tool(ToolActivity::Progress(update))`, between its `Started` and `Finished`: `update.call_id` and `update.progress`, a `ToolProgress` with `output` (`ToolOutput`s, each `stream` and `text`), `status`, `done` and `deadline`, each set only when the tool reported it. `guest/components/aw-output-cli` draws them with `set_live`.
- `aw::status::set(&lines)` keeps a few lines on screen under the input and the spinner, such as usage after each turn; `aw::status::clear()` removes them. A line is spans of text with a `Color` (`Accent`, `Success`, `Warning`, `Error`, `Muted`) and `bold()`. The hook needs `#[aw::hook(permissions(status = 1))]` and the manifest grant, at most 8 lines; setting more lines than granted is refused whole with `StatusError::Denied`, which `?` turns into `aw::Error::Denied`. aw removes control characters, keeps at most 1 KiB of text a line, cuts lines to the width and draws nothing without a terminal. `guest/components/aw-status-usage`, aw's usage status line, is a complete example: output middleware that passes every event on and draws its line after each completion, with a `/usage` command, a `show_usage` switch (`/show-usage`) and a run-time `fields` setting (see [Settings and slash commands](#settings-and-slash-commands)).

```rust
use aw::status::{self, Color, Line, Span};

/// Shows the model, usage and context fill under the input.
fn show_usage() -> aw::Result<()> {
    status::set(&[Line::new()
        .with(Span::new("fable-5-2").color(Color::Accent).bold())
        .with(Span::new(" · 41k in / 5.2k out · $0.12 · "))
        .with(Span::new("ctx 18%").color(Color::Muted))])?;
    Ok(())
}
```

## Changing the manifest

A hook granted `manifest = true`, and declaring it with `#[aw::tools(permissions(manifest))]`, reads and changes the running agent's manifest through `aw::manifest`. aw keeps the file's comments and order when it writes a batch. It asks the user first when a batch widens what the agent can do and refuses widening without a chat (`ManifestError::NeedsApproval`). Read `summary.applies` to tell the model when a batch takes effect. `NextStep` means it can apply between steps if the driver offers a boundary, or at the next turn. `NextTurn` means it waits for the next turn. `Restart` means it takes effect only after aw restarts. No hook may edit its own entry or one that holds `manifest` (`ManifestError::Denied`). `guest/components/aw-tools-manifest` is a complete example.

```rust
use aw::manifest::{self, Edit, Position};

/// Puts a retry middleware above the model and switches the model.
async fn tune() -> Result<String, manifest::ManifestError> {
    let retry = Edit::add_hook("name = \"retry\"\nkind = \"model\"\nsource = \"aw:model-retry@0.2\"").at(Position::First);
    let applied = manifest::apply(&[retry, Edit::set_config("llm", "model", "claude-sonnet-5-5")]).await?;
    Ok(format!("a {} change:\n{}", applied.class, applied.diff))
}
```

`manifest::preview(&edits)` says what a batch would change without changing anything, `manifest::current()` returns the file, `manifest::available()` lists aw's published components (each a `manifest::Component` with its `source`, the `entry` line that names it, its `kinds`, `description` and the `grants` it asks for), and `manifest::undo()` restores it as it was before the last batch.

## Calling other hooks

A hook can call the head of any kind's stack through the module of that kind: `aw::model::complete(req)`, `aw::tools::list()`, `aw::tools::call(call)`, `aw::prompt::ask(question)`, `aw::output::notify(event)` and so on. A driver shows each completion with `aw::driver::render(events)`, which sends the events to the output stack while it assembles the message and returns a `Completion`: the message, its tool calls, the stop reason and usage, and whether it was cut short (`interrupted`). A completion is cut short when the user interrupts it, or when the model's events end without a `ModelEvent::Stop`; its message then holds what arrived, without the tool calls, which must not run. Output hooks only observe. Before it waits for its first message, a driver calls `aw::driver::close_dangling_calls()`, so that a session resumed after aw was killed during a turn goes on: it gives each tool call left without a result the error `the session ended before this call finished. It may have taken effect. Check before you try it again.`, runs nothing, and does nothing in any other session. A driver is built from these calls; see `guest/components/aw-driver-default` for a complete one. The manifest's `uses` field picks which named stack a hook's calls go to.

aw sends every `aw::tools::call` through the gates before a tool runs, so no hook asks the gates itself: a driver calls `aw::tools::call` and never `aw::gate::check`. When the call does not run, because the gates denied it, no gate allowed it, no tool of that name is listed or a gate's answer named another tool, it returns `Err(aw::Error::Denied(reason))`; a driver gives the model a refused result with that reason and reports `ToolActivity::Refused` to the output stack. `aw::tools::call` returns only the result and discards the call's progress. A driver runs the model's calls with `aw::driver::run_tool(call)` instead: it relays the call's progress (`ToolActivity::Progress`, at most every 100 ms) and reports `Refused` to the output stack, never to the conversation, and returns a `ToolOutcome`: `Ran(result)`, `Refused(reason)`, or `Interrupted { duration_ms }` when the user pressed Ctrl-C. The call is then already cancelled, and the driver records a result for it (`ToolResult::interrupted`) and ends the turn, as the default driver does. aw itself reports `ToolActivity::Started` once the gates allow a driver's call and `Finished` with the duration it measured, from after approval to the tool's return; a driver never reports either. An output hook receives a call's `Progress` only between its `Started` and `Finished`. Driver, input, context, model and tools hooks may call tools, and a call from any of them but the driver reaches the gates with the hook's name as `origin`. A gate, prompt or output hook that does not also implement `Tools` gets `Denied` for every call. `aw::gate::check` remains for a gate that wraps others. A driver built against an older `aw-sdk` that still calls `gate::check` keeps working, but the gates run twice for each call, asking the user twice when the gate asks: rebuild it without that call.

The host reports `ToolActivity::Started` to the driver's output stack after approval and `Finished` with the measured duration. A driver reports only refusals. Output hooks can check `run.result.is_interrupted()` and use `aw::terminal::set_live` for temporary lines with the terminal grant. Use `aw::display::CallView` to show a call safely. Gates can attach the full call to a question with `.with_tool_call(&call)` for prompts that support expansion.

A tools middleware passes on the call it was given with `next.call(call)`, once, without the gates being asked again. If it changes the call or makes another, for example a code-mode tool that runs several, aw gates that call with the middleware as `origin`; see [Tool calls and gates](01-concepts.md#tool-calls-and-gates).

## Model providers

`aw::http` sends requests over `wasi:http` and reads Server-Sent Events from the response with `response.into_body().events()`, and `aw::provider` turns them into model events. Both provider crates are on crates.io at each aw version; depend on them at your `aw-sdk` version. The `aw-provider-anthropic` crate maps aw's request to the Anthropic Messages API and its stream back to model events, which is all `aw-model-anthropic` does:

```rust
use aw::prelude::*;
use aw_provider_anthropic::{self as anthropic, Options};

#[derive(serde::Deserialize)]
struct Claude {
    model: String,
    api_key: aw::Secret<String>,
}

#[aw::hook]
impl Model for Claude {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let options = Options {
            model: self.model.clone(),
            max_tokens: 64000,
            effort: None,
        };
        anthropic::complete(anthropic::BASE_URL, self.api_key.expose(), &req, &options).await
    }
}
```

The hook needs an `http` grant for each host it calls, such as `permissions = { http = ["api.anthropic.com:443"] }`, and `schemes = ["http"]` to speak plain HTTP. A pattern grant such as `*:443` never reaches an IP address, `localhost` or a name that resolves to an address that is not public; those need the host granted by name. `aw::http::Request::with_method` sends any method, and `response.headers()` lists every header.

A hook that reads `file:` URLs reads them through `wasi:filesystem` (`std::fs`), so it reaches only the directories `fs` grants; decoding `data:` URLs needs no grant. `http` is the only scheme to grant, and aw enforces it.

A model hook can say how to set it up, so that `aw init --model <source>` and `aw add` can configure it without anyone reading its docs. Each `setup(…)` preset names a provider, the config key the model id goes in and the models it suggests, the first one recommended; `key(…)` names the variable the API key comes from and the config key that reads it, and `endpoint(…)` where the API is, which a variable can move. The hook is offered an `http` grant for the endpoint, with `schemes = ["http"]` when its URL is plain HTTP, and for each host in `http = [...]`; `config(…)` adds literal config. A component can carry several presets, as `aw-model-openai` does for OpenAI and Ollama:

```rust
use aw::prelude::*;
use aw_provider_openai::{self as openai, Options};

/// A model at an OpenAI-compatible API.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Example {
    model: String,
    api_key: aw::Secret<String>,
    base_url: String,
}

#[aw::hook(
    setup(
        id = "example",
        label = "Example",
        model = "model",
        models = ["example-large", "example-small"],
        key(env = "EXAMPLE_API_KEY", config = "api_key"),
        endpoint(config = "base_url", default = "https://api.example.com/v1", env = "EXAMPLE_BASE_URL"),
    ),
)]
impl Model for Example {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let key = Some(self.api_key.expose().as_str());
        openai::complete(&self.base_url, key, &req, &Options::new(self.model.clone())).await
    }

    async fn models(&self) -> aw::Result<Vec<ModelInfo>> {
        openai::list_models(&self.base_url, Some(self.api_key.expose().as_str())).await
    }
}
```

`models()` lists the models the backend offers, for setup to pick from and for the status line's context fill and cost: `ModelInfo::with_context_window(tokens)` and `ModelInfo::with_pricing(&aw::Pricing::new(input, output))` (US dollars per million tokens) record what the backend knows, as `aw.context-window` and `aw.pricing`. A model hook names its provider in usage with `Usage::with_provider("name")`, as `aw.provider`, and counts in `input_tokens` only input neither read from nor written to the cache. `aw-provider-anthropic` and `aw-provider-openai` have `list_models` and do both. A hook that leaves it out returns `aw::Error::Unsupported` when it has no presets, and its presets' models when it has; setup then offers the presets' models. `aw init` and `aw add` run `models()` in a sandbox with exactly the preset's grants, and only when the key's variable is set. A model middleware passes `models()` on to the next model hook unless it overrides it.

`aw-provider-openai` does the same for the Chat Completions API of OpenAI and compatible servers: `openai::complete(base_url, api_key, &req, &Options::new(model))`, with `openai::BASE_URL` or `openai::OLLAMA_URL`; `api_key` is an `Option`, since local servers need none. It absorbs the differences between servers, such as tool calls that arrive whole, and names the fix in its errors: the key's variable, `ollama pull <model>`, `ollama serve`.

`aw::model::complete(req)` always returns the events: a completion that fails, also before it starts, ends with a `ModelEvent::Error`. A hook that asks a model something and needs only the answer reads it with `aw::model::complete(req).await.text().await?`, which returns that error, as `aw-context-compact` does. Events that end without a `ModelEvent::Stop` were cut short, so `text()` returns `Error::Unavailable` rather than half an answer. In a driver, `aw::driver::render` keeps what arrived, without the tool calls, and sets `interrupted` on the `Completion`, and `ended_early` too when it was the model and not the user that cut it short; the default driver then fails the turn. In a chat aw counts such a turn as failed whatever the driver returns, as it does after a `ModelEvent::Error`: queued messages go back into the input line. An output hook tells the two apart with `aw::terminal::interrupted()`, which completes at once when the user pressed Ctrl-C in the turn.

## Settings and slash commands

A config field can be a *setting*: the user changes it with a flag (`--tone pirate`) and, if you allow it, during a session with a command (`/tone pirate`) or `/set <hook>.tone pirate`. Derive `aw::Settings` on the config and mark each setting with `#[setting(…)]`; the derive writes the declarations into the component's metadata, and nothing else is needed:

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
impl Context for Tone {
    async fn prepare(&self, mut req: Request, next: &Next<Self>) -> aw::Result<Request> {
        req.system.push(format!("Answer in a {} tone.", self.tone));
        next.prepare(req).await
    }
}
```

The field's doc comment is the setting's help (or `doc = "…"`). `flag` adds `--<key>` (`flag = "name"` renames it), `runtime` lets it change during a session, and `command` (which needs `runtime`) adds `/<key>` (`command = "name"`). The type comes from the field: `String`, `bool`, integers, floats, or `Option` of one; for others, say `one_of = [...]` or `json`. A `json` setting, such as a list, a map or a nested struct, is written as JSON and checked against everything its config key takes, at every depth ([AW0138](08-error-reference.md#aw0138)). Typed alone, the command of a `bool` setting switches it; for other types it opens a picker. `values = ["a", "b"]` or `values = models` says what the picker offers, `models` being the hook's own `models()`. A field that takes a secret anywhere can never be a setting: the derive refuses an `aw::Secret<T>` field, and aw refuses a component whose setting targets a key that takes secrets ([AW0320](08-error-reference.md#aw0320)). A changed setting takes effect at the next turn. Drivers read run-time settings with `aw::config::<Self>()` at the start of each turn. aw starts a new instance of other hooks with the new config, which they read through `&self`. `aw::State` and the conversation carry over.

Commands that run code are methods of an `#[aw::commands]` impl on the hook's type. Each becomes `/<method name>`; the doc comment is its summary, and `#[command(name = "…", summary = "…", args = "<topic>")]` overrides them. A method takes `&self` and optionally `args: &str`, the rest of the line, and returns an `Outcome`:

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

`Outcome::done(text)` shows the text (`Outcome::quiet()` nothing), `Outcome::submit(text)` sends it to the agent as the user's message, `Outcome::choose(question, command)` asks the question and runs `/<command> <key>` with the answer, and `Outcome::Exit` ends the session. An error is shown to the user as the command's failure. A command runs in the hook's own instance with its own grants, between turns. A component may offer only commands and implement no kind. For commands known only at run time, such as one per file, implement `aw::Commands` (`list` and `invoke`) yourself and export it with `aw::export_commands!(Type)`; `aw-skills` does this. A component exports one set of commands.

An input hook dispatches the lines it reads with `aw::commands::run(line)`, which returns `None` for a line that is not a command and fails with `CommandError::Unknown` for one no one offers, and lists every command with `aw::commands::list()`. `run` needs the `terminal = true` grant, since it acts for the user; `list` needs none. The default input hook, `aw-input-stdin`, reads an unknown command on its own (`/modle`) as a mistake and answers `unknown command /modle; /help lists the commands`, and one with text after it (`/fix the bug`) as a message. Its own `/help` and `/quit` are commands only on their own, so `/help me debug this` is a message too. A hook that replaces it should do the same: people start messages with `/`.

## Errors

Every trait method returns `aw::Result<T>`; an error from a model hook reaches its caller as the stream's `ModelEvent::Error`. Pick the `aw::Error` variant that says what went wrong, with a message that reads as a sentence: `InvalidInput` for a request the hook cannot handle, `Unavailable` for something worth retrying (`aw-model-retry` retries these), `Backend` for a failure on the other side, `Denied` when a grant is missing. aw shows the message to the user as it is.

## Testing

Trait methods are ordinary async functions, so a hook's logic can be unit-tested natively: `cargo test --target x86_64-unknown-linux-gnu` (or your host's triple) in the crate.

`aw test` builds the crate and runs each case in `tests/*.toml` against the hook, with scripted neighbours: the hooks it calls with `next`, the model, the tools and the terminal. It writes every call and answer, and the hook's status lines when they change, to `tests/<case>.golden` the first time and compares them on every later run; a difference fails the test and shows the changed lines. Delete the golden file to accept a new behaviour.

```toml
# tests/rm.toml: a gate refusing `rm`.
[[call]]
check = { name = "run", arguments = '{"command":"rm -rf /"}' }
```

| Field | Meaning |
|---|---|
| `kind` | The kind to test. A case without `[[call]]` needs one kind, so name it when the component exports several. |
| `config`, `permissions`, `limits` | The hook's `config`, grants and limits, as in a manifest. |
| `replies` | Text replies of the scripted model, one per completion. |
| `input` | Lines of user input, for `input.next` and the terminal. |
| `keys` | Keys the terminal reads: one character, `enter`, `escape`, `tab`, `up`, `down`, `left`, `right`, or a named key such as `page-up` or `f1`. |
| `files` | Files in the granted directory, by relative path inside it; an absolute path or `..` is refused (AW0125). |
| `[[tools]]` | Tools the next tools hook offers: `name`, `description`, `schema`, and the `result` it returns. |
| `[[call]]` | The calls to make, in order; each sets one of `run`, `next`, `prepare`, `complete`, `models`, `list`, `call`, `check`, `ask`, `render` (a text reply, with `usage = { input, output, cache-read, cache-write, reasoning, model, provider, cost }` if given), `notify` (`session-start`, `session-end`, `turn-start`, `turn-end`), `notify-tool` (a tool call starting and finishing). Without any, the kind's main function runs with a short prompt. |

`aw test --record` sends model requests to the model hooks of the selected manifest instead (`-m <path>` or a name), and saves the replies to `tests/<case>.transcript.json` and the calls to the golden file. Later runs replay the transcript offline.

Hooks written in Rust can also drive the harness from `cargo test` in a host crate, with `aw_test::Harness`:

```rust ignore: host-side test code; aw-test is a host crate, which the snippet check does not build
let mut hook = Harness::load(wasm)?
    .with_model(Transcript::from_replies(["Hi!"]))
    .start()
    .await?;
hook.complete(request).await;
insta::assert_snapshot!(hook.record());
```

[← Capabilities and limits](04-capabilities-and-limits.md) · [Back to contents](contents.md) · [Next: WIT interfaces →](06-wit-interfaces.md)
