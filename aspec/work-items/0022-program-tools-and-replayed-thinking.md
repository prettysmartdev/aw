# Work Item: Bug

Title: Program tools without a shell, and replayed thinking after a reload
Issue: none (found in a chat log)

## Summary
- `aw-tools-shell` can grant one program instead of a shell: with `program = ["cargo"]` the tool is `cargo`, takes `args` as a list, and runs the program with exactly those arguments, through no shell.
- After a reload changes the tools, or a compaction keeps the last turns, a conversation on an Anthropic model goes on instead of failing every later request with "Invalid `signature` in `thinking` block".

## User stories

### User story 1
As a: user

I want to:
grant the agent `cargo` with whatever subcommands and flags it needs, and nothing else

So I can:
let it build and test without granting a whole shell, and without the model wrapping commands in shell scripts

### User story 2
As a: user

I want to:
add a tool, by hand or through `aw-tools-manifest`, in the middle of a conversation with Claude

So I can:
keep chatting; today the next request and every retry fail with a 400 and the session is lost

## Implementation details
- `aw-tools-shell` (component): config `program`, mutually exclusive with `shell`, and `name`. `shell` mode keeps the `command` string as one last argument; `program` mode passes `args` items one argument each. The tool is named `shell`, or the program's file name, unless `name` is set. A config that sets both, or an empty list, or a name a tool can't have, fails when the hook starts, with a message saying what to set.
- `aw-provider-anthropic` (guest crate): when a request replays signed or redacted thinking, it sends `thinking: {type: "adaptive", block_binding: {prefix_mismatch_behavior: "drop_block"}}` and `anthropic-beta: thinking-binding-controls-2026-08-01`. The API then drops the thinking blocks whose conversation changed (the `system` prompt, the tools or an earlier message) instead of refusing the request. Requests without replayed thinking are unchanged, so models that don't think, or don't take adaptive thinking, never get the field.
- No host or WIT change. The check is the provider's: a provider that replays no opaque reasoning (the Chat Completions API of `aw-provider-openai`) has nothing to do.

## UX
- No new error codes. The 400 no longer happens; the model answers without the reasoning of the turns before the change.
- The `program` tool's description tells the model the arguments reach the program as plain text.

## Security
- `program` mode narrows what a grant can do: only the granted program starts, and `;`, `|`, `$(…)` and quotes are arguments, not commands. Nothing widens; the default gate still asks before every call. The program can still run other code (`cargo run`, build scripts), as the docs say.

## Edge cases
- Two `aw-tools-shell` hooks need different tool names; the first hook with a name answers it. `program` mode names the tool after the program, so `sh` and `cargo` hooks no longer collide.
- `/model` to a model that doesn't take adaptive thinking (Claude Haiku 4.5), in a conversation that already has thinking blocks, is refused by the API. The listed models all take it.
- The first request that replays thinking adds the `thinking` field, which may miss the prompt cache once.

## Tests
- Unit (`aw-provider-anthropic`): the field is sent with replayed signed or redacted thinking and not without.
- Unit (`aw-tools-shell`): defaults, program names, conflicting and empty configs and their messages.
- End to end (`aw-test`): a `program` tool passes each argument as given, and runs no shell.

## Documentation
- `docs/03-manifests.md`: the `aw-tools-shell` row, a "One program or a shell" section, and what a reload that changes the tools does to Anthropic thinking.
