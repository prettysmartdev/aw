# Work Item: Feature

Title: aw-tools-manifest: let the agent edit its own manifest without widening its grants
Issue: https://github.com/prettysmartdev/aw/issues/28

## Summary
- A hook granted `manifest = true` reads the running agent's manifest and changes it one structured edit at a time through `aw:host/manifest`. Each batch goes through the same classification and turn-boundary reload as a hand edit (#7), so the agent can add a middleware or change a config value that takes effect next turn, while anything that widens what it can do still needs the user at the terminal. `aw-tools-manifest` offers this as tools to the model and as `/manifest` and `/manifest undo` to the user.

## User stories

### User story 1
As a: user

I want to:
ask the agent to "add a retry middleware" or "use sonnet from now on"

So I can:
change the agent from the chat, with the change written to `aw.toml` (comments and order kept) and running from the next turn.

### User story 2
As a: user

I want to:
be asked before any edit the agent makes gives it more, refused when nobody can be asked, and able to undo its last edit

So I can:
let the agent tune itself without it granting itself the network, a secret or a weaker gate.

### User story 3
As a: hook author

I want to:
call `aw::manifest::{current, preview, apply, undo}` with typed edits

So I can:
build tools or commands that change the agent without writing TOML by hand.

## Implementation details
- **WIT**: new `aw:host/manifest@0.1.0` (`wit/aw-host/manifest.wit`), imported by world `hook`. `edit` variant (`add-hook`, `remove-hook`, `set-config`, `unset-config`, `set-permissions`, `set-limits`, `move-hook`, `set-binding`), `position` (`first`, `last`, `before`, `after`), `class`, record `summary { class, diff, changes }` and `error` (`denied`, `invalid`, `conflict`, `needs-approval`, `declined`, `failed`). Functions `current`, `preview`, `apply` and `undo`, all `async`: the session's run loop answers them, and `apply` may wait on the user. The issue's record `preview` is `summary`, since WIT forbids a record and a function of one name; `undo` is added for `/manifest undo`.
- **L0 `aw-data`**: `Permissions.manifest` / `Grants.manifest` and `PermissionRequest::Manifest` (metadata `permissions.manifest`); `classify` reports `manifest (new)` as widening and `manifest (removed)` as narrowing. `manifest::edit(file, edits, below) -> Edited { text, targets }` writes edits with `toml_edit` (0.23, sharing `toml_datetime`, `toml_parser` and `toml_writer` with `toml` 0.9), keeping comments, key order and table order; added or moved hooks are re-laid with spread table positions. A default hook is removed through `[aw] remove`; a hook only below the file can otherwise not be edited (`ManifestError::NotInFile`, AW0142). `aw add`'s append writer uses it. `manifest::ManifestHistory` (`<state>/manifest-history/<sha256 of the manifest path>/<n>.toml` plus `<n>.sha256`, the digest of what that edit wrote) and `ManifestLock` (an exclusive, non-blocking `flock` on the manifest file itself, since nothing else may be written beside it; the write replaces the file by rename, so the edit also re-reads the file under the lock and refuses on any difference).
- **L1 `aw-engine`**: host `aw:host/manifest` (`host/manifest.rs`): refuses without the grant (`DeniedCapability::Manifest`, AW0233), else sends a `ManifestRequest { hook, call }` to the session and waits; logs each applied batch at info with its class, changes and diff. `SessionFrontend::manifest` answers it on the run loop (`ManifestCall`, `ManifestAnswer`, `ManifestRefusal`, `EditSummary`). `ReloadTrigger::Manifest`. `aw:host/manifest` is a provided import.
- **L2 `aw-command`**: `edits.rs` on #7's `Reloader`: take the edit lock, check the file is what the session runs (or the last edit wrote), make the edits, resolve, refuse self-edits and edits to any entry holding `manifest` (AW0234), classify, then `Reloader::stage` (approve if widening through `ReloadApproval`, refuse without a chat with AW0230, fetch and pin), check the file again, back it up, write the file atomically and the lock, record the bytes in `HostWrites` and queue `TurnBoundary::reload`. The watcher skips a change whose bytes are exactly what the host wrote, so the write is not approved or reloaded twice. If the reload at the boundary fails, the staged edits are rolled back (file, lock and backups). `undo` restores the newest backup only over the file that edit wrote, through the same path.
- **L3 `aw-cli`**: the hook's spinner line is held while the approval prompt is up.
- **Guest**: `aw::manifest` in `aw-sdk` (`Edit`, `Position`, `Class`, `Preview`, `ManifestError`, all `#[non_exhaustive]`); `permissions(manifest)` in the macros. Component `guest/components/aw-tools-manifest`: tools `manifest_show`, `manifest_add_hook`, `manifest_remove_hook`, `manifest_set_config`, `manifest_set_permissions`, `manifest_set_limits`, `manifest_move_hook`, `manifest_bind`, `manifest_preview` (underscores: provider tool names allow no dots), command `/manifest [undo]`, grant `manifest = true`. Published as `aw:tools-manifest`; not in the defaults.

## UX
- Tool line: `● manifest_add_hook retry  ✓ neutral · 0.1s`; refusals end `✗ denied`, `✗ conflict`, `✗ needs approval`, `✗ declined`.
- A widening batch asks `Hook `manifest` asks to change the manifest. These changes widen what the agent can do:` with the changes and diff, then `Apply? [y/N]`; no answers `manifest edit declined; nothing changed`. Undo asks `Undoing the last manifest edit widens what the agent can do:`.
- New codes: AW0142 an edit names a hook the file does not have (usage; name one of the file's hooks, or add a `replace = true` entry); AW0233 a hook without the grant called `aw:host/manifest` (runtime; `permissions = { manifest = true }`); AW0234 an edit of the hook's own entry or one holding `manifest` (runtime; edit the file yourself); AW0235 the file changed on disk, or another aw holds the edit lock (runtime; send the next message, or wait); AW0236 nothing to undo (runtime). AW0230 and AW0231 are reused from #7.

## Security
- New `security.md` rule 23: the manifest grant is widening; only the session's own manifest file; no edit of the caller's own entry or of any entry holding `manifest`, at any class; every batch classified and approved as rule 22; atomic write under a lock, refused on a changed file. Rule 2 and rule 22 mention `aw:host/manifest`.
- The approval is the host's, never a gate's: an allow-all gate does not approve a widening edit.

## Edge cases
- Edits on top of earlier edits not yet running are checked against the last written text and classified against what that edit would run; approvals carry over.
- An edit that changes nothing returns its (empty) summary and writes nothing.
- A comment-only change by hand between edits is a conflict.
- Undo after the user edited the file by hand is a conflict; undo of an edit whose reload failed has nothing to undo, since the failed edit was rolled back.
- A packaged agent (#9, not built) must refuse `aw:host/manifest`; recorded for #9.

## Tests
- Unit: `manifest::edit` per edit, failure paths and snapshot tests of comments and order (`aw-data`); history and lock; SDK conversions; component argument parsing; error codes and docs.
- End-to-end (`crates/aw/tests/pty.rs`): the model adds a retry middleware and changes a config value, both running next turn; a widening edit asks behind an allow-all gate, `n` writes nothing, `y` writes and reloads without asking again, and under `-p` it is refused (AW0230, needs-approval) with the file unchanged; a self-edit, an edit to another holder and adding a holder are refused (AW0234); a concurrent change on disk is a conflict (AW0235) and nothing is written; `/manifest undo` restores the file, asking because it widens, and a second undo reports AW0236.

## Documentation
- `docs/manifest.md` (the grant, edits from the agent, history and undo), `docs/chat.md` (`/manifest`), `docs/wit.md`, `docs/capabilities.md`, `docs/writing-hooks.md` (`aw::manifest`), `docs/errors.md` (generated); skills.

## Follow-up: onboarding, `available` and `suggest`
Owner requests on this pull request: the manifest tools are on from the first run, the first run suggests a first message that sets up the usage line, and suggesting a next message is a capability any granted hook can use.

- **First run and `aw init`** ask a fourth question, `Let the agent add hooks and change its own setup?` (Yes by default), and on yes write `aw-tools-manifest` as `[[hook]] name = "manifest"`, `kind = "tools"`, `permissions = { manifest = true }` into the new manifest (`aw_data::STARTER_MANIFEST`); it is not a default hook. `aw init` without a terminal leaves it out: nobody answered, so deny by default applies, as for files. Asking is the consent rule 23 needs; `cli.md` says "at most four questions".
- **`aw:host/manifest.available`** (`async func() -> result<list<component-info>, error>`, needs `manifest = true`): each published component's `source`, the `entry` line that names it (`source = "aw:<name>@<maj.min>"`, or `path = "…"` in a development build), its `kinds` (exports, plus `commands`), a one-line `description` and requested `grants` (as `aw check` words them). The published-components table gains a JSON info column that `cargo xtask sync` writes from each component's crate `description`, its exports and its metadata permissions; `Components::available()` (L0) reads it, or the local files in a development build. `aw::manifest::available()` and `Component` in the SDK; tool `manifest_available` in `aw-tools-manifest`, which `manifest_add_hook`'s description points to.
- **`aw:host/terminal.suggest`** (`func(text: string) -> result<_, error>`, sync): suggests the user's next message. Its own grant, `suggest = true` (`Permissions.suggest`, `Grants.suggest`, `PermissionRequest::Suggest`, metadata `"suggest": true`, `permissions(suggest)` in the macros), not part of `terminal`; gaining it widens and losing it narrows. Without it: `io` naming the grant and AW0237 (runtime) once per instance. The engine sanitises (`sanitize(…, Keep::Plain)`, first line, 200 characters) and drops it when `info.chat` is false, then hands it to `Terminal::suggest`. L2's `ChatTerminal` holds one pending suggestion, the last wins, and the next `read_line` takes it and passes it to `Console::read_line(prompt, Option<Suggestion>)`. The host's first-run onboarding (`FirstRunCommand` → `RunCommand::suggestion(ONBOARDING_SUGGESTION)`) uses the same slot. L3 draws the placeholder dim with a dim `⇥ tab` (`tab` without Unicode) via rustyline's hinter, binds Tab to insert it on an empty line, and any other edit drops it.
- **Tests**: L0 classify and published table; L2 `a_suggestion_is_shown_on_the_next_line_only_and_the_last_one_wins`, `nothing_is_suggested_without_a_chat`, `only_the_run_after_first_time_setup_suggests_a_first_message`; L3 `a_suggestion_shows_until_the_user_types`; harness `crates/aw-test/tests/suggest.rs` with `fixture-settings` (granted: next line shows it, sanitised and cut; multi-line keeps its first line; denied once with the grant named; none in a one-shot run); PTY: first run shows the suggestion and writes the manifest hook, the second run does not show it; onboarding end to end with a fake model: Tab and Enter send it, the model calls `manifest_available` then `manifest_add_hook` for `aw-status-usage` with `status = 1` and `show_usage = true`, the widening prompt is answered `y`, and the next turn draws `anthropic · <model> · … in / … out`.
