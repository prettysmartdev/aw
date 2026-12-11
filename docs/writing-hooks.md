# Writing a hook

A hook is a WebAssembly component that implements one step of the agent loop: reading input, preparing the request, calling a model, offering tools, deciding on tool calls, asking the user, showing output or reacting to lifecycle events. You write it in Rust with `aw-sdk`, which hides the WIT bindings: one trait per hook kind and an attribute that exports it.

The crate's API documentation (`cargo doc -p aw-sdk --open` in `guest/`) has an example on every item. This page walks through the common cases.

## A new hook crate

Hooks build for `wasm32-wasip3` with the nightly toolchain pinned in `guest/rust-toolchain.toml` (`make setup` installs it). Until `aw-sdk` is published, depend on it by path:

```toml
[package]
name = "my-hook"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
aw-sdk = { path = "../aw/guest/aw-sdk" }
serde = { version = "1", features = ["derive"] }
```

```sh
cargo build --release --target wasm32-wasip3
```

The component is `target/wasm32-wasip3/release/my_hook.wasm`. Add it to a manifest with the kind it implements:

```toml
[[hook]]
name = "signature"
kind = "context"
path = "target/wasm32-wasip3/release/my_hook.wasm"
```

## The hook's value and its config

A hook is a type implementing its kind's trait. aw creates one value per component instance from the hook's `config` in the manifest, so the type is usually just its config:

```rust
use aw::prelude::*;

/// Adds a signature line to every system prompt.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Signature {
    #[serde(default = "default_line")]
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

A config value that fails to parse fails the hook's first call with a message naming the key. Wrap API keys in `aw::Secret<String>`: its `Debug` output is redacted, it cannot be displayed or serialised, and `expose()` gives the value where it is needed. In the manifest, write the key as `{ env = "NAME" }` so it comes from the environment.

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
    async fn check(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<Decision> {
        if call.name.contains("delete") {
            return Ok(Decision::Deny("deleting is not allowed here".into()));
        }
        next.check(call).await
    }
}
```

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

Add `schemars = "1"` to the crate's dependencies. A tools hook sees files only through its `fs` grants; `aw::fs::granted_dirs()` lists them, and `std::fs` works inside them.

## State, logs and the conversation

- `aw::State<T>` stores a typed value in the session's state, which outlives any one component instance. Prefix keys with the hook's purpose: `const SEEN: aw::State<u32> = aw::State::new("my-hook.seen");`, then `SEEN.get()`, `SEEN.set(&3)` or `SEEN.update(|n| *n += 1)`.
- `aw::log!(info, "read {path}")` writes to the session log; fields go before the message: `aw::log!(warn, { "attempt": 2 }, "retrying")`.
- `aw::Conversation::load()` reads the conversation so far. `Conversation::append` adds a message; usually only the driver does.

## Calling other hooks

A hook can call the head of any kind's stack through the module of that kind: `aw::model::complete(req)`, `aw::tools::list()`, `aw::gate::check(call)`, `aw::prompt::ask(question)`, `aw::output::render(events)` and so on. A driver is built from these calls; see `guest/components/aw-driver-default` for a complete one. The manifest's `uses` field picks which named stack a hook's calls go to.

## Model providers

`aw::http` sends requests over `wasi:http` and reads Server-Sent Events from the response with `response.into_body().events()`. `aw::anthropic` maps aw's request to the Anthropic Messages API and its stream back to model events, which is all `aw-model-anthropic` does:

```rust
use aw::anthropic::{self, Options};
use aw::prelude::*;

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

The hook needs an `http` grant for each host it calls, such as `permissions = { http = ["api.anthropic.com:443"] }`.

## Errors

Every trait method returns `aw::Result<T>`. Pick the `aw::Error` variant that says what went wrong, with a message that reads as a sentence: `InvalidInput` for a request the hook cannot handle, `Unavailable` for something worth retrying (`aw-model-retry` retries these), `Backend` for a failure on the other side, `Denied` when a grant is missing. aw shows the message to the user as it is.

## Testing

Trait methods are ordinary async functions, so a hook's logic can be unit-tested natively: `cargo test --target x86_64-unknown-linux-gnu` (or your host's triple) in the crate. The SDK's own crates are tested this way by `make test`. To run a hook in a real session, offline, use the `aw-test` harness in `crates/aw-test`, which runs a manifest in-process against a scripted terminal and a fake model API.
