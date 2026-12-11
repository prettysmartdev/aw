# Work Item: Task

Title: Contract revision before 0.1: names, layers, versions, terminal and status lines
Issue: https://github.com/prettysmartdev/aw/issues/29

## Summary
- The third of three pull requests for #29, covering items 10, 11, 12 and 14. Hooks come from one ordered stack of layers with one way to replace a hook (`replace = true`) and one way to remove one (`[aw] remove`), and `:` is reserved for plugin hooks. Manifests and component metadata say which aw they need. Terminal keys cover tab, the arrows and named keys, `read-line` returns lines as typed, and hooks granted `status = N` keep status lines on screen through the new `aw:host/status`. The spec and docs stop describing interfaces and macros that do not exist.
- Items 1, 2, 5, 8 and 9 are in work item 0006; items 3, 4, 6, 7 and 13 in 0007.

## User stories

### User story 1
As a: user

I want to:
add a plugin or a base manifest without it silently taking the place of my gate

So I can:
trust that only an entry that says `replace = true` replaces a hook.

### User story 2
As a: user

I want to:
get "update aw" when a manifest or component needs a newer aw

So I can:
fix the real problem instead of chasing unknown-field errors.

### User story 3
As a: hook author

I want to:
keep a line of usage, cost and context fill under the input, updated after each turn

So I can:
show the session's state without writing escape codes into the scrollback.

### User story 4
As a: hook author

I want to:
read arrows, tab and named keys, and get the lines the user typed

So I can:
build pickers and dispatch my own slash commands in the input hook.

## Implementation details
- **Layers (item 10), `aw-data`.** `aw_data::layers` holds `LayerKind` (defaults, base, plugin, manifest, agent, runtime, lowest first), `Layer<T>` and the one `merge`. A layer adds hooks above those below; `replace = true` replaces the hook of the same name in its place; `[aw] remove` drops hooks below. A name used below without `replace` is AW0118; `replace` or `remove` of a name nothing below has is AW0119. `Layer::plugin` names hooks `<plugin>:<hook>` and only adds. `resolve` builds the defaults and manifest layers through it; bases, plugins, agents and run-time settings will use the same merge when they land. `:` in a manifest hook name is AW0129 unless the entry replaces a plugin hook.
- **Versions (item 11), `aw-data`.** `AW_VERSION` and `check_requires` (semver). `[aw] requires` and `manifest` are read from a minimal shape after the syntax check and before the full parse, so AW0117 and AW0103 come before unknown-field errors. `aw:metadata` gains `"aw": 1` (absent means 1) and `"requires"`; an unknown version or unmet requirement is `MetadataError::Version` or `Requires`, shown as AW0316 by `aw inspect`, `aw add` and session start. The SDK macro writes `"aw":1`.
- **Keys and raw lines (item 12), WIT `aw:host/terminal`.** `key` gains `tab`, `up`, `down`, `left`, `right` and `named(string)`; the host maps crossterm keys in `aw-cli` and the harness parses the same names. `read-line` returns lines as typed: `aw-command` no longer turns `/help` and `/quit` into anything, and `aw-input-stdin` dispatches them, with a hint for an unknown `/word`. The host line editor still completes `/help` and `/quit` from `SLASH_COMMANDS` until slash commands are declared by components (#17).
- **Status lines (item 12), WIT `aw:host/status`.** `set(lines: list<status-line>) -> result<_, error>`, a line being a list of `span { text, color, bold }`. The engine (`aw-engine/src/host/status.rs`) owns the decisions: the grant, the line count, one slot per granted hook in manifest order, control-character removal, and clearing the board when the session ends. It passes the whole board to `Terminal::status`. The frontend (`aw-cli/src/statusline.rs`) only draws: as the line editor's hint while the user types, so rustyline redraws it under the input, and below the cursor during a turn, erased before each write and drawn again after it; it cuts lines to the width and coalesces redraws to one per 50 ms. `aw-sdk` adds `aw::status` (`Line`, `Span`, `Color`, `set`, `clear`) and `permissions(status = N)`.
- **Spec and docs (item 14).** `decide`, `model-stacks`, `#[aw::command]`, `#[derive(Settings)]` and `#[derive(Decide)]` are gone from `aspec/`; settings and code-backed slash commands are described as not designed yet. The skills say `aw::Error` has six variants, the sixth (`Failed`) being the host's. `plugin.json` loses the `skills` key, which the Agent Plugins 1.0.0 schema does not allow, and `cargo xtask skills` checks every key against that schema.

## UX
- AW0117 (configuration, exit 2): the manifest needs a newer aw; fix: update aw or change `requires`.
- AW0118 (configuration, exit 2): a hook name is already used by a lower layer; fix: `replace = true`, another name, or `[aw] remove`.
- AW0119 (configuration, exit 2): `replace` or `remove` names no hook below; the message lists the names there are.
- AW0129 (configuration, exit 2): `:` is reserved for plugin hooks.
- AW0222 (runtime, the session continues): a hook showed status lines without the grant, or more than granted. The whole call is refused and its earlier lines stay.
- AW0316 (integrity, exit 3): a component's metadata version is unknown or its `requires` is not met; fix: update aw or use a component built for it.
- AW0103's fix now says a newer aw wrote the manifest.
- `aw check`, `aw inspect` and `aw add` show `status N lines` with the other grants and requests.
- Status lines: `accent` cyan, `success` green, `warning` yellow, `error` red, `muted` dim, bold; cut with `…` (`~` without Unicode); nothing without a terminal.

## Security
- Deny by default extends to status lines: no grant, no lines (rule 16). A refused call shows none of its lines; the host strips control characters so a hook cannot move the cursor or write outside its slot.
- Names cannot be taken over: only `replace = true` replaces, plugins only add, and plugin state is keyed by the full `<plugin>:<hook>` name (rule 17).
- A newer manifest or component is refused before any of it is read, so an old aw never ignores a restriction it cannot parse (rule 18).

## Edge cases
- A manifest that replaced a default by name only now gets AW0118: add `replace = true`. `aw add` refuses a name a default uses.
- `defaults = false` leaves no defaults to replace or remove: `replace` or `remove` of a default name is AW0119.
- `set` with fewer lines than before erases the rows left over; `set([])` removes the hook's slot; a board that did not change is not redrawn.
- Status updates made while the user types show at the next keypress: the line editor cannot be redrawn from outside.
- Metadata without `"aw"` is version 1, so components built before this change still load.
- A line such as `/etc/hosts: …` or a lone `/` is a message, not a command.

## Tests
- Unit: `aw-data` layers merge (add, replace in place, remove, name taken, not below, plugin prefix), `requires` before unknown fields, reserved `:`, `status` grant range, metadata `aw` and `requires`; `aw-engine` status board slots, sanitising and denial messages, key names; `aw-command` raw lines and status forwarding, every new code in the error table and `aw explain`; `aw-cli` palette, cutting, drawing, column tracking, hints and key mapping; `aw-sdk-macros` `status = N`; `xtask` plugin.json schema checks; `aw-input-stdin` command parsing.
- Component: `crates/aw-engine/tests/session.rs` runs the context fixture with status lines granted, without a grant and with too many lines; `aw-input-stdin`'s `commands` golden case.
- End to end: `crates/aw/tests/pty.rs` checks status lines drawn under the input in a real pseudo-terminal.

## Documentation
- `docs/manifest.md` (`requires`, `remove`, `replace`, a Layers section, `status`), `docs/capabilities.md` (the `status` grant), `docs/chat.md` (slash commands from the input hook, status lines), `docs/wit.md` (`aw:host/status`, keys, raw lines, metadata `aw` and `requires`), `docs/writing-hooks.md` (terminal and status lines), `docs/errors.md` (generated).
- Skills: `aw-manifests`, `aw-input-hooks`, `aw-output-hooks`, `aw-prompt-hooks`, `aw-hook-testing`, and the error list in every hook skill.
