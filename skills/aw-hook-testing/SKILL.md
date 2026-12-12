---
name: aw-hook-testing
description: "Tests aw hooks with `aw test`, golden files and recorded model transcripts, and from Rust with the aw-test Harness. Use when writing, fixing or updating test cases for an aw hook crate, when `aw test` reports a difference from a golden file, or when recording model replies for a hook test."
---

# Testing aw hooks

`aw test` builds the hook crate in the current directory (or the one given) for `wasm32-wasip3` and runs every `tests/<case>.toml` against the built component. The hook's neighbours are scripted: the next hook of its stack, the model, the tools, the gate (it allows every call) and the terminal. Every call the case makes, every call the hook makes to a neighbour and every answer is written as text.

- No `tests/<case>.golden` yet: it is written and the case counts as recorded. It holds every call and answer, the screen, and a `status [...]` line whenever the hook's status lines change.
- A golden file exists: the text must match it. A difference fails with exit code 1 and shows the changed lines, `-` golden and `+` now.
- The change is intended: delete the golden file and run `aw test` again, then review the new file before committing it.

## A case

```toml
# tests/deny-rm.toml
config = { blocked = ["rm"] }

[[call]]
check = { name = "run", arguments = '{"command":"rm -rf /"}' }
```

Without `[[call]]` the case makes the kind's main call with a short prompt: `run`, `next`, `prepare`, `complete`, `list`, `check`, `ask` or `render`. See [references/case-format.md](references/case-format.md) for every field.

## Model replies

- `replies = ["Hi!", "Done."]` scripts one text reply per model completion.
- `aw test --record -m <manifest>` sends the hook's model requests to that manifest's model hooks instead, and saves the replies to `tests/<case>.transcript.json` and the calls to the golden file. Later runs replay the transcript offline. Record once, review both files and commit them; never record in CI.

## Golden files

- Commit golden files and transcripts with the code.
- Keep cases small: one behaviour per case, named for it (`deny-rm.toml`, `retry-on-overload.toml`).
- Cover the failure paths too: a denied call, an error from the next hook, malformed config.

## From Rust

Host crates can drive a built component directly with `aw_test::Harness`, for tests that need assertions beyond a golden file:

```rust ignore: host-side test code; aw-test is a host crate, which the guest snippet check does not build
use aw_test::{Harness, Transcript};

let mut hook = Harness::load(wasm)?
    .with_model(Transcript::from_replies(["Hi!"]))
    .with_config(config)
    .start()
    .await?;
let reply = hook.complete(request).await;
insta::assert_snapshot!(hook.record());
hook.stop().await;
```

`with_tool(spec, result)`, `with_input(lines)`, `with_terminal(..)`, `with_permissions(..)` and `with_live_model(..)` script the other neighbours; `with_conversation(messages)` sets the conversation the session starts with, and `hook.conversation()` reads it.

## Unit tests

Trait methods are ordinary async functions: test a hook's logic natively with `cargo test --target <host triple>` in the crate, and keep `aw test` for the hook's behaviour through its interface.
