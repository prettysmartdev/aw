# Work Item: Feature

Title: Hot-swappable manifests: reload at the turn boundary, with approval for widening changes
Issue: https://github.com/prettysmartdev/aw/issues/7

## Summary
- Editing a running agent's manifest changes its hook graph at the next turn, without a restart and without losing the conversation or any hook's state. A change that widens what the agent can do applies only after the user approves it at the terminal; without a chat it is refused.

## User stories

### User story 1
As a: user

I want to:
add a retry middleware, a tool or another model to `aw.toml` while I chat

So I can:
try it on the next message, with the conversation intact.

### User story 2
As a: user whose agent can write its own project directory

I want to:
be asked before any change to the manifest gives the agent more than it had

So I can:
let the agent edit files without it granting itself the network, a secret or a weaker gate.

## Implementation details
- **L0 `aw-data`**: `aw_data::manifest::classify(before, after) -> Classification` (pure): `class` (`Narrowing < Neutral < Widening`, the highest found), `changes` (one `Change` per capability gained or lost, `hook: text`), `hooks` (`HookDelta`: added, removed, changed, moved), `restart` (what a running session cannot take: the driver, `[aw.paths]`, `[aw.log]`) and `diff` (`unified_diff`, an LCS line diff with three lines of context). It compares the merged result hook by hook; unbound manifests borrow kinds from the running one when the source is unchanged. `ResolvedManifest` keeps the file text, `[aw] defaults`, `remove`, `requires` and the lock's pins (`pin`, `digest_of`); `ResolvedConfig::references` lists the variables `{ env = … }` reads; `Settings::keep_runtime` carries run-time values over.
- **L1 `aw-engine`**: routes between hooks live in a shared `Routes` table looked up at call time, so `Graph::reconfigure` links and starts (`Actor::start`, eagerly) only new and changed hooks, reusing the engine and the pre-linked instances of the others, then swaps the routes in one step; dropped handles end removed and replaced instances. `Session::reconfigure(new, prepared, settings) -> Result<Reconfigured, EngineError>` also re-routes the registry and the status board. `TurnBoundary::reload(ReloadTrigger)` queues a reload; at the boundary (#17's, after setting re-creations) the run loop asks `SessionFrontend::reload` for a `Reload` and reports through `SessionFrontend::reloaded`. `Builtin::Reload` is `/reload`. New `EngineError::NeedsRestart` and `EngineError::Start`.
- **L2 `aw-command`**: `reload::Reloader` resolves the file, classifies, asks `ReloadApproval` (or refuses without a chat) before fetching when the change already widens, prepares, classifies again with kinds bound and asks for anything not yet approved; a poll-based watcher on the manifest and lock (200 ms, one quiet poll of debounce); `Interrupts::hang_up` for `SIGHUP`. `RunFrontend: Frontend + ReloadApproval`; `StatusKind::Reloaded`.
- **L3 `aw-cli`**: `ReloadApproval` for the terminal: changes, coloured diff, `Apply? [y/N]` read through the session's console.
- **L4 `aw`**: `SIGHUP` on Unix feeds `Interrupts::hang_up`.
- No WIT change.

## UX
- `↻ manifest reloaded: retry added to model`; the approval prompt and `manifest reload declined; the agent runs as before` (`aspec/uxui/cli.md`, Reloads).
- New codes: AW0230 widening reload without a chat (runtime class; fix: restart aw), AW0231 the changed manifest could not be loaded or started, or needs a restart (runtime; the cause's fix), AW0232 the manifest cannot be watched (a warning). The issue's AW0227–AW0229 were taken by #17.

## Security
- New `security.md` rule 22 (a running agent never widens without the user) with the classes and reasons; rule 2 points at it. The prompt is drawn by the host; gates, decision models and "always" are never consulted. Approval comes before anything is fetched from a new registry or read from a new directory outside the manifest's.

## Edge cases
- Remove and re-add the same name, `replace = true`, a re-stacked or rebound gate, a changed registry host and a reordered `[aw] remove` classify by the merged result.
- A changed gate config is widening: it is the gate's policy.
- A reload whose merged manifest equals the running one (comments, the lock rewritten by the last reload) does nothing and says nothing.
- A declined reload leaves the file as edited; the next change is classified against the running graph.
- The driver runs the whole session, so a reload that changes it, `[aw.paths]` or `[aw.log]` is refused with AW0231 before anything is asked.
- `SIGHUP` reloads instead of ending aw; a hung-up terminal still ends the chat through end of input.

## Tests
- Unit: `classify` table tests, one per row of the classes plus bypasses (`aw-data`); `Settings::keep_runtime`; approval request and restart refusal (`aw-command`); error codes and docs.
- End-to-end (`crates/aw/tests/pty.rs`): a retry middleware, a changed model config and a tools hook with no grants reload mid-chat with the conversation intact; a hook with `fs` write on the project edits `aw.toml` to grant itself `http` behind an allow-all gate: the reload asks, `n` keeps the agent, and a later change asks again and `y` applies; under `-p` the same edit is refused with AW0230; `/reload` with an invalid file reports AW0231 and the chat goes on.

## Documentation
- `docs/manifest.md` (Reloading), `docs/chat.md` (`/reload`), `docs/errors.md` (generated).
