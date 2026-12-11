# Work Item: Feature

Title: v0 phase 2: the first agent
Issue: https://github.com/prettysmartdev/aw/issues/3

## Summary
- `aw` in a terminal now chats with a real agent: Claude with file tools, built from default components written with `aw-sdk`. `aw run -p` and piped stdin run one prompt and print only the answer.

## User stories

### User story 1
As a: user

I want to:
run `aw -m examples/aw.toml` and chat, approving each change the agent makes to my files

So I can:
use a coding assistant whose every step is a sandboxed component.

### User story 2
As a: user

I want to:
run `aw run -p "…"` or pipe a prompt in, and get only the answer on stdout

So I can:
use the agent from scripts.

### User story 3
As a: hook author

I want to:
write a hook as one trait impl with typed config, state, logging and HTTP helpers, without touching WIT bindings

So I can:
replace or extend one step of the loop in a few lines of Rust.

## Implementation details
- WIT (`aw:hooks@0.1.0`, `aw:host@0.1.0`, still unreleased): thinking parts carry their signature; model events gain `thinking-signature` and `error`; `hook-error` gains `unavailable` (retryable); `output.show-tool` reports tool activity (started, finished, refused); `aw:host/terminal` is line reads, key reads, `write` and `write-status`, `interrupted`, and `info` with stream capabilities, `interactive` and `chat`.
- `guest/aw-sdk` (`aw`): one trait per kind with `next: &Next<Self>`; per-kind modules to call the head of any stack; `#[aw::hook]` and `#[aw::tools]` from `guest/aw-sdk-macros`; `aw::config` and `Secret<T>`; `aw::log!`; `State<T>`; read-only `Conversation`; `Events` streams; `aw::http` over `wasi:http` with an SSE parser; `aw::anthropic` request and stream mapping; `output::Assembler`. Bindings are generated from SDK-local worlds in `guest/aw-sdk/wit/sdk.wit` that only compose `aw:hooks`, `aw:host` and WASI interfaces; components import only what they use.
- Default components in `guest/components/`: `aw-driver-default`, `aw-input-stdin`, `aw-context-basic`, `aw-model-anthropic`, `aw-model-retry`, `aw-output-cli` (output and prompt), `aw-tools-fs`, `aw-gate-ask`.
- `aw-data` (L0): `Defaults::builtin()` maps the default hooks (driver, input, context, gate, output, prompt) to the components in `target/wasm32-wasip3/release`; `Defaults::from_dir` is the seam phase 5 replaces with OCI digests. `ResolvedManifest::history_file()`.
- `aw-engine` (L1): the `Terminal` trait behind `aw:host/terminal`; a hook that reads a key with no one to answer ends the session with `EngineError::NeedsTerminal`.
- `aw-command` (L2): `ChatTerminal` puts aw's chat rules on a frontend `Console`: one-shot and piped input, `/help` and `/quit`, the Ctrl-C rules through `Interrupts`; `-p, --prompt` in the catalogue; `StatusKind::Working` for compile progress; AW0501.
- `aw-cli` (L3): `ChatConsole` with rustyline (per-manifest history, bracketed paste, Alt-Enter and Ctrl-J newlines, completion) and crossterm key reads; the live compile block; SIGINT feeds `Interrupts`.

## UX
- Chat as in `aspec/uxui/cli.md`: `›` prompt, `⠋ thinking 3s`, streamed Markdown, `thought for 6s`, one line per tool call, inline approvals, `Press Ctrl-C again to exit`, the dim session id on exit.
- Compile progress is one spinner per component collapsing into one `Ready` line; nothing when cached.
- AW0501 (usage, exit 2): a hook needs an answer from the user but aw is not in a terminal; fix: run in a terminal or allow the tools in the gate's config.
- An empty `-p` is a usage error before anything compiles.

## Security
- Default components get no grants beyond the manifest's: the example grants `aw-tools-fs` the working directory and `aw-model-anthropic` only `api.anthropic.com:443`.
- The API key reaches only the model hook, as a `Secret` that is redacted in `Debug` and cannot be displayed or serialised.
- `aw-tools-fs` reaches files only through its `fs` grants: a path outside them fails in the sandbox, and the model gets the failure as the tool result.

## Edge cases
- Ctrl-C while a turn runs keeps the partial answer and drops tool calls not yet started; a second press within two seconds exits with 130. Tools already running are not interrupted.
- A model call that fails is shown in a chat and the prompt returns; in a one-shot run it ends the run (AW0204, exit 1).
- Retries happen only when the call fails before any event arrives; an error mid-stream is shown.
- The model is refused tools it was not offered, and the driver stops a turn after `max_steps` model calls.
- Empty piped stdin ends the session quietly.

## Tests
- unit: SDK config decoding, `Secret` redaction, SSE parsing, Anthropic request and stream mapping and error statuses, `Assembler`, macro expansion and pass-down; output-cli Markdown at every chunking, styles and tool lines; tools-fs paths; chat input rules and the Ctrl-C double press; CLI parsing of `-p`; line editor helpers.
- component (`crates/aw-test/tests/agent.rs`): golden screen and request transcripts of the default agent against `FakeAnthropic` and `ScriptedTerminal`: terminal and piped output, colour on and off, approve, refuse, always, retry, failed turns in chat and one-shot, AW0501.
- end-to-end (`crates/aw/tests/example.rs`, `pty.rs`): `examples/aw.toml` with `-p`, piped stdin, AW0501, a failed model call and an empty prompt; in a pseudo-terminal, a multi-turn chat with an approved and a refused tool call, Ctrl-C twice to exit, and Ctrl-C stopping a turn.

## Documentation
- `docs/chat.md` (new), `docs/writing-hooks.md` (new), `docs/manifest.md` (default hooks and their settings), `docs/commands.md` (`-p`, history), `docs/errors.md` (AW0501).
