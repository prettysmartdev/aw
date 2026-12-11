# Work Item: Feature

Title: v0 phase 4: more hooks
Issue: https://github.com/prettysmartdev/aw/issues/5

## Summary
- aw talks to OpenAI and OpenAI-compatible servers such as Ollama, runs shell commands and MCP tools when granted, compacts long conversations, and reports every session end and error to lifecycle hooks. First run offers OpenAI, and Ollama when it is running.

## User stories

### User story 1
As a: user

I want to:
run `aw` with only Ollama running and press Enter at each question

So I can:
chat with a local model without an API key.

### User story 2
As a: user

I want to:
grant `process = ["sh"]` to `aw-tools-shell`, or point `aw-mcp` at my MCP servers

So I can:
let the agent run commands and use MCP tools, and nothing else.

### User story 3
As a: hook author

I want to:
start a granted program with `aw::process::Command` and stream its output

So I can:
wrap a CLI as a tool without writing host code.

## Implementation details
- WIT: `aw:host/process` is implemented. `spawn` takes a program, args, cwd and an env overlay; the child has stdin, stdout and stderr streams, `wait` and `kill`. `aw:hooks/types` `tool-result` gains `status: option<string>`, a short outcome such as `exit 1` that output hooks show.
- `aw-data` (L0): `Permissions.process` lists programs: bare names found on the host `PATH`, or absolute paths. `PermissionRequest::Process` reads requests from component metadata.
- `aw-engine` (L1): `host/process.rs` holds the policy (exact allowlist, cwd mapped through granted dirs, env overlay) and the child (spawn, pipes, wait under the call deadline, kill on drop). Test cases accept `limits`; `CaseOptions.path` lets `aw test` find granted programs.
- `aw-command` (L2): first run (`init.rs`) lists Anthropic, OpenAI and Ollama in `PROVIDERS`. Ollama is offered only when a `LocalModels` probe finds it on `OLLAMA_HOST` or `127.0.0.1:11434`; its models come from `/api/tags`. A question with one answer is not asked.
- `aw-sdk`: `aw::process`, `aw::openai` (Chat Completions, sharing the streaming loop with `aw::anthropic`), `ToolResult::with_status` and `Events::text`.
- Components: `aw-model-openai`, `aw-tools-shell`, `aw-mcp` (stdio and streamable HTTP, tools only), `aw-context-compact`. `aw-driver-default` notifies `error` for every failed turn, and `session-end` when a one-shot run fails.
- `aw-output-cli` shows a tool's status and shows MCP tools `server__tool` as `server/tool`.

## UX
- Tool lines show the status before the duration: `● shell cargo test  ✗ exit 101 · 0.4s`.
- OpenAI errors name the fix: a rejected key names the variable; an unreachable Ollama says `ollama serve`, an unknown Ollama model `ollama pull <model>`; 429 and 5xx are retryable.
- New error: `AW0216`, in the denied range: a hook started a program it was not granted; the fix is `permissions = { process = ["<program>"] }`.

## Security
- `security.md` rule 5: programs are denied by default and granted per hook by exact name or path. No shell, no path search beyond the host `PATH`'s absolute directories, cwd only inside granted dirs, `LD_*` and `DYLD_*` refused in the overlay, and the call deadline bounds waiting. A granted program runs with the user's rights, outside the sandbox; the trust table says so.
- `aw-mcp` stdio servers are programs too and need a `process` grant.

## Edge cases
- `./tool`, `../bin/tool`, `/usr/bin/../bin/env`, `tool `, `tool; sh` and `sh -c tool` are refused unless granted exactly; a granted name does not grant its resolved path.
- Children still running when the instance ends are killed.
- OpenAI streams tool calls by index; servers that omit the index or send arguments as an object are accepted.
- Compaction runs after `next.prepare` and cuts only at user messages, so a tool call is never separated from its result.

## Tests
- Engine (`sandbox.rs`): allowlist and argument smuggling, no grant, env overlay and stdin, cwd outside grants, deadline kill.
- Harness goldens for every default component (`aw-test/tests/cases.rs` fails when one has none).
- Agent tests with loopback fakes: OpenAI and Ollama streams, compaction continuing a conversation, MCP over stdio and HTTP, a failed one-shot run.
- Command: first-run offers with an injected probe and a loopback Ollama.
- E2E: example manifests run or pass `aw check`.

## Documentation
- `docs/manifest.md`, `docs/chat.md`, `docs/writing-hooks.md`, `docs/errors.md`; skills `aw-manifests`, `aw-model-hooks`, `aw-tools-hooks`, `aw-hook-testing`.
