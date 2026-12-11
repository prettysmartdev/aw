# Work Item: Task

Title: contract revision: per-hook state, the conversation interface, and room to grow in the types
Issue: https://github.com/prettysmartdev/aw/issues/29 (items 1, 2, 5, 8 and 9)

## Summary
- No hook can read or write another hook's state, and only the driver, or a hook granted `conversation = "write"`, can change the conversation, which the host keeps as a documented, append-only JSON Lines log.
- The types gain extension points (`ext`, `custom`) so additive data needs no new package version, carry what providers and MCP send (redacted thinking, images in tool results, reasoning tokens, refusals), and each function has one way to fail and no "no opinion" answer.

## User stories

### User story 1
As a: user

I want to:
add tools and MCP components without them being able to switch off my gate or rewrite what the model is told

So I can:
trust that "always allow" and the conversation mean what I chose.

### User story 2
As a: hook author

I want to:
read the conversation and my own state from any language

So I can:
write hooks without the Rust SDK's serialisation.

### User story 3
As a: hook author

I want to:
pass on what a provider or MCP server sends that aw has no field for

So I can:
use new provider features without waiting for a new WIT version.

## Implementation details
- WIT: `aw:host/conversation` (`messages`, `length`, `tail`, `append`, `replace`), typed with `aw:hooks/types.message`. The worlds move to their own package, `aw:worlds`, because `aw:host` now uses `aw:hooks` and `aw:hooks` worlds import `aw:host`, which WIT forbids as a cycle.
- L0 `aw-data`: `session` holds the on-disk session layout (`hooks/<hook>/<key>`, `conversation.jsonl`, `blobs/<sha256>`, `lock`), `path_segment` escaping, the conversation's JSON types, `ConversationLog` (open with torn-tail recovery, append, replace, blob store) and `SessionLock`. `ConversationAccess` and `permissions.conversation` in the manifest, `PermissionRequest::ConversationWrite` in metadata, `ResolvedHook::writes_conversation`.
- L1 `aw-engine`: `StateStore` scopes keys by hook name; `ConversationStore` holds the messages in memory and owns the session's `ConversationLog`; one mutex covers both for the whole of each operation, so `length` and `tail` are served from memory and never see a write half done. `SessionBuilder::build` takes the session's `SessionLock` and keeps it in the services shared by every hook, so it covers state writes too. A refused write sends `Denial { capability: ConversationWrite }`. `SessionBuilder::conversation` seeds it; `SessionOutcome::state(hook, key)` and `conversation()` read a finished session; the harness gains `with_conversation`, `Running::conversation` and `conversation` lines in the record, and cases a `[[conversation]]` table.
- L2 `aw-command`: AW0220 and its fix; `aw check` lists the grant.
- WIT types: `ext` (namespaced key, JSON value) on `request` (`meta`), `tool-spec`, `tool-result`, `usage`, `check-request` and `question`; `custom` in `part`, `result-part` and `model-event`; `redacted-thinking` in `part` and `model-event`; `tool-result.content` is `list<result-part>` (text, blob, custom), a type of its own because WIT types may not recurse; `stop-reason` gains `refusal` and `other(string)`; `usage.reasoning-tokens`; `role.system` is gone (system prompts are `request.system`). `check-request { call, spec, origin, ext }` is what a gate gets; `question` gains `source` and `ext`.
- WIT functions: `model.complete` returns only `stream<model-event>`, every failure its `error` event; `tools.call` returns `result<tool-result, hook-error>` and the end of the stack refuses an unknown tool with `invalid-input`; `gate.check` answers `allow` or `deny`, with no `pass`. `call-outcome` is gone.
- Spec: `wit.md` rule 2 (0.x: every change is a new version with a host adapter; additive data goes in `ext`/`custom`), rule 9 (one way to fail), rule 10 (the turn boundary is the driver's call to the head of `input`).
- Providers: Anthropic `redacted_thinking` blocks round-trip, `refusal` maps to `refusal`, tool results send their images; OpenAI reads `reasoning_tokens`, maps `content_filter` to `refusal`, and sends a tool result's images in a user message after it. MCP images and audio become blob parts and tool `annotations` become `ext` `mcp.annotations`.
- Guest: `aw::Conversation` uses the interface; `State<T>` is unchanged in shape and documented as per-hook JSON; `permissions(conversation = "write")` in the macros. `aw-context-compact` replaces the conversation instead of keeping a summary in state; `aw-gate-ask` keys its state `always`.

## UX
- AW0220 (runtime): "hook `x` was denied writing the conversation", help: `permissions = { conversation = "write" }`.
- AW0221 (runtime): "another aw is using the session in <dir>", help: "another aw is using this session: close it, or start a new session".
- AW0314 (integrity): the conversation log has a bad or missing header, an unknown version, or a corrupt complete line ("line 3 of the conversation log <path> is not a valid message: …"), help: restore the line or start a new session.
- AW0315 (integrity): a blob the conversation names is missing or does not hash to its name, help: restore the file or start a new session.

## Security
- New rules 14 and 15 in `security.md`.

## Edge cases
- Hook names with `:` (plugins), names that differ only in case, Windows device names: escaped by `path_segment`.
- A write that cannot be persisted leaves the conversation as it was; bytes a failed append left behind are truncated before the next.
- A crash mid-append leaves a last line with no newline: it is ignored on load and truncated before the next append. A torn header alone is an empty log.
- The same blob in several messages is stored once. Blobs a replace drops stay on disk.
- Concurrent appends and replaces from several hooks are ordered by one lock; a second aw process on the session fails fast with AW0221.
- Messages appended after a `replace` follow the replaced messages.
- A model hook that returns `Err` before streaming: its caller gets a stream holding the error event.
- MCP content with invalid base64: a text placeholder instead of the blob.

## Tests
- unit: provider mapping of redacted thinking, refusals, reasoning tokens and images in tool results; MCP content to parts; escaping, the log's documented format, append then reload, replace then append, a torn last line, a corrupt middle line, a bad header and an unknown version, a missing or changed blob, a blob stored once, concurrent appends and a replace racing them, the session lock and its release, per-hook scoping, a failed write, permission parsing and metadata.
- component: a tools hook cannot read the gate's state, cannot forge it, and cannot write the conversation without a grant (AW0220 event); a granted hook can; compaction replaces the conversation and later messages follow it.

## Decisions
- The conversation is an append-only JSON Lines log, `conversation.jsonl`, not one JSON document rewritten on every change. Rewriting the whole file made every append O(n) in the length of the conversation, and base64 blobs made n large. With JSONL an append is O(1): one write of the new line and an fsync. A crash can only tear the last line, and loading drops a torn last line that has no newline, so no write is ever half seen. `replace`, which compaction uses, stays atomic by writing the whole log to a temporary file, syncing it and renaming it over the log. Blob bytes live once in `blobs/<sha256>` and lines carry the hash, which keeps lines small and stores a repeated image once.
- One lock per session in the process, held across the in-memory change, blob writes, the file write, fsync and rename, so memory and disk always agree; one exclusive advisory lock on `sessions/<id>/lock` per process, held for the session's lifetime and failing fast, so two aw processes never interleave writes.
- Blobs that a replace no longer references are kept; collecting them is left for later.

## Documentation
- `docs/wit.md` (packages, host interfaces, session files), `docs/capabilities.md`, `docs/manifest.md`, `docs/writing-hooks.md`, `docs/errors.md`, the skills.
