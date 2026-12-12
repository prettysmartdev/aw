# Work Item: Feature

Title: Open Responses over stdio
Issue: https://github.com/prettysmartdev/aw/issues/45

## Summary
- `aw -s` runs a live session for another program over stdin and stdout. A new host interface, `aw:host/stdio`, behind a new `stdio = true` grant, lets one hook speak a protocol there, and the published component `aw-openresponses` speaks the Open Responses WebSocket transport's messages, one JSON object per line.

## User stories

### User story 1
As a: developer embedding aw in another program

I want to:
start `aw -s`, write `response.create` lines to its stdin and read Open Responses events from its stdout

So I can:
drive an aw agent from any Open Responses client without a terminal or an HTTP server.

### User story 2
As a: user

I want to:
know that a client on stdin can neither change my agent's grants nor approve its tool calls unless I configured it to

So I can:
expose an agent to a program safely.

## Implementation details
- **WIT** (in place; `aw:host@0.1.0` is unreleased): `aw:host/stdio` (`read-line`, `write-line`, `error { unavailable, denied, invalid(string), closed }`), imported by the hook world; `terminal.info` gains `live`.
- **L0 `aw-data`**: the `stdio` grant on `RawPermissions`, `Permissions` and `Grants`; `PermissionRequest::Stdio`; written by `NewHook::to_toml`; `classify` reports gaining it as widening and losing it as narrowing.
- **L1 `aw-engine`**: `host/stdio.rs` checks the grant (AW0240) and then stdio mode (`TerminalInfo::stdio`, AW0241), each told once per instance, checks a written line (UTF-8, no `\n`/`\r`, at most `MAX_STDIO_LINE` = 16 MiB) and hands lines to the session's `Terminal::read_data_line`/`write_data_line`. `TerminalInfo` gains `live` and `stdio`. The harness's `ScriptedTerminal::stdio` and a case's `stdin = [...]` run a hook in stdio mode.
- **L2 `aw-command`**: `FlagId::Stdio` (`-s`/`--stdio` on `aw` and `aw run`); `FlagSpec::conflicts` and `UsageError::Conflicts` (AW0500) for `-s` with `-p`. `RunCommand` calls `RunFrontend::stdio_mode` first, skips the first run, and runs on `ChatTerminal::stdio`: no chat, live, terminal writes to the status stream, terminal reads at end of input, data lines through `Console::read_data_line`/`write_data_line`. `Interrupts::terminate` (SIGTERM) and a first Ctrl-C stop a stdio session cleanly: the turn is interrupted, then stdin reads as ended. `jsonl` words errors, notices and status lines as JSONL log records.
- **L3 `aw-cli`**: `StdioConsole` reads stdin (lines over the limit or not UTF-8 skipped, as `invalid`) and writes stdout under a lock with a flush per line; the frontend prints errors, notices and status as JSONL in stdio mode.
- **L4 `aw`**: SIGTERM calls `Interrupts::terminate`.
- **SDK**: `aw::stdio` (`read_line`, `write_line`, `StdioError`), `permissions(stdio)`, `terminal::Info::live`. The default driver keeps a `live` session going after a failed turn.
- **Component `aw-openresponses`**: one component exporting `input`, `context`, `output` and `prompt`, so one instance shares the response in flight. `request` parses and checks client lines; `response::Responder` turns turns, model events and tool activity into events, and is unit tested without I/O.

## UX
- `aspec/uxui/cli.md` "Stdio mode": stdout only protocol lines, stderr JSONL, exit 0 on end of input, Ctrl-C or SIGTERM, a failed turn does not end the session, AW0500 for `-s -p`, no OSC.
- The client sees refusals as the transport's `error` envelope naming the parameter, and continues on the next line.

## Security
- `stdio` is a new grant, widening, never a default (`security.md` rule 16). Only `write-line` writes stdout in stdio mode.
- A client cannot change grants, settings or the manifest: widening reloads and edits are refused without a chat (AW0230); `model` is only checked against what runs; `instructions` reach the system prompt for one turn and never the conversation.
- Gate questions are declined unless the hook's config says `approvals = "client"`; that config change is to a prompt hook, which is widening (rule 23).

## Edge cases
- A line not JSON, not UTF-8 or over 16 MiB: error envelope, next line read.
- `previous_response_id` not the last completed response, or the response after a failure: `previous_response_not_found` (404).
- A stream that ends without a stop (Ctrl-C, SIGTERM): `response.incomplete`, reason `interrupted`; `max_tokens`: reason `max_output_tokens`.
- stdin closes while a question waits for the client: the question fails as unavailable.
- Lines arriving while a question waits are queued and run after it.

## Tests
- Unit: L0 grant, metadata and classify; L2 flag conflict, stdio `TerminalInfo` and JSONL; L3 line reading; SDK macros; the component's request parsing (every supported and refused field) and event translation.
- Harness: `aw-openresponses/tests/{refused,deny,client}.toml`.
- Contract (`crates/aw-test/tests/openresponses.rs`): every line validated against the vendored Open Responses 2026-04-24 schema (`crates/aw-test/fixtures/openresponses`, Apache-2.0), with `aw:` items stripped and `aw:` events skipped; ported scenarios: response, sequential responses, system prompt (instructions), image input, multi-turn (a seeded first request), tool calling refused, aw tools as `aw:` items, both approval modes, a failed completion.
- E2E (`crates/aw/tests/stdio.rs`, through `examples/openresponses.toml`): one line and exit 0; three turns with continuation, a bad line and `previous_response_not_found`; a failed response not continued; SIGTERM mid-turn ends `response.incomplete` and exits 0; `-s -p` is AW0500. stdout is checked against the schema and stderr as JSONL.

## Documentation
- `docs/02-chatting.md` (Serving an agent over stdio), `docs/04-capabilities-and-limits.md`, `docs/06-wit-interfaces.md`, `docs/03-manifests.md`, `docs/02-chatting.md`, `docs/07-command-reference.md` and `docs/08-error-reference.md` regenerated, `README.md`, `examples/openresponses.toml`.
- `aspec/uxui/cli.md`, `aspec/architecture/wit.md`, `security.md`, `grand-architecture.md`.
- Skills: `aw-input-hooks`, `aw-output-hooks`, `aw-manifests`.
