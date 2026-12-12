# Work Item: Task

Title: Architecture audit, part 3: spec drift, stale docs and skills, and authoring checks
Issue: none; from an architecture audit of `main` (follows 0009 and 0010)

## Summary
- The spec no longer reads as if unbuilt features were current behaviour: each is marked "planned" with the open issue that will build it. `wit.md` and `grand-architecture.md` match the WIT, the engine, the repository tree and what `cargo xtask layers` enforces.
- The skills and user docs match the code after parts 1 and 2, and `cargo xtask skills` now compiles every Rust snippet in `skills/` and `docs/` against the current `aw-sdk`, so they cannot drift again unnoticed. Hook authors get `aw::terminal::Style` for SGR styling that the host keeps, which the default input and output hooks now use.

## User stories

### User story 1
As a: hook author

I want to:
copy a snippet from a skill or `docs/writing-hooks.md` into my crate

So I can:
start from code that compiles against the SDK I build with.

### User story 2
As a: hook author

I want to:
style terminal text with `aw::terminal::Style`

So I can:
colour output without writing escape codes, knowing aw shows what I write.

### User story 3
As a: contributor

I want to:
read the spec and see which parts exist and which are planned, and where

So I can:
work on the right issue and not build on what is not there.

## Implementation details
- `aspec/`: "planned (#N)" for `[[plugin]]` and Agent Plugins (#19), `[[agent]]` overrides (#20), `extends` (#10), settings, `[aw.aliases]`, component flags and slash-command arguments (#17), `aw-skills` (#18), `awpkg` and packaged agents (#9, #10), reloads (#7), the Cranelift-free build (#8) and OpenRouter (#13). The pooling allocator and shell completions are marked planned with no issue. `wit.md`: `meta` is the `ext` of `request`; `event` has a `custom` case; a row for `wasi:config`; the deadline counts compute (rule 9); only `aw-sdk` and the fixtures use `wit-bindgen`. `grand-architecture.md`: the layout lists `examples/`, `plugin.json` and the dotfiles; tenet 3 and the guest-side section state the dependency table `cargo xtask layers` enforces (the frontend uses only Layer 2, the binary only the frontend).
- Guest: `aw::terminal::{Style, Sgr, CLEAR_LINE}` in `aw-sdk` (`terminal/style.rs`); `aw-output-cli`'s `Style` delegates its colours to it and `aw-input-stdin` uses it, so no component writes escape codes by hand. `aw::__export!` emits wit-bindgen's export glue only when it builds a component (WebAssembly, outside a test build); otherwise the `Guest` impl is only type-checked, so the SDK's own tests, native or checked for `wasm32-wasip3`, need no `unsafe`, and the test module's `#[allow(unsafe_code)]` is gone.
- `xtask skills`: every fenced `rust` block of `skills/**` and `docs/*.md` is compiled as its own crate under `target/skill-snippets/`, for `wasm32-wasip3`, with the guest toolchain and `guest/Cargo.lock`, `--offline`. A block that cannot compile is fenced `rust ignore: <reason>`; `ignore` without a reason, or any other attribute, is a problem at its line. Errors are reported at the Markdown file and line.
- No WIT type changes; `terminal.wit` names prompt hooks in its doc comment.

## UX
- `cargo xtask skills` prints `skills ok: N, M Rust snippets compile`, or each problem as `<file>:<line>: <compiler error>`.
- No new error codes.

## Security
- `Style` writes only SGR sequences, and `CLEAR_LINE` only `\r` and `ESC [ 2K`: what security rule 16 lets through. A unit test checks every rendition against that rule.
- One `unsafe` allow removed (the SDK's test module); none added.

## Edge cases
- A hook crate's test build, and any native build, exports nothing: nothing ever called that glue, since only a component's exports are reached, through the component model.
- The snippet check needs the guest's dependencies in the local Cargo cache; `make lint` runs the guest's clippy first, which fetches them.

## Tests
- Unit: `Style` (escapes, plain output, what the host keeps); `rust_snippets` (fences, `ignore` with and without a reason, indented fences).
- Tooling: `cargo xtask skills` compiles the 25 snippets in `make lint`.

## Documentation
- `docs/writing-hooks.md` (styling, status errors, compilable snippets), `docs/manifest.md` (layers that exist today), `docs/commands.md` (session directory, `[aw.paths]`, `[aw.log]`), the skills (tools, driver tool loop, model presets and providers, output and input styling, manifests, test case `models`).

## Deferred
- Quotas on state and conversation size: the spec sets none beyond the per-value cap, and choosing limits, their manifest fields and error codes is a design decision for its own issue.
