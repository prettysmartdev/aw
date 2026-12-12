# Work Item: Feature

Title: Terminal state through OSC
Issue: https://github.com/prettysmartdev/aw/issues/43

## Summary
- In a chat, aw tells the terminal what the session is doing (working, waiting for the user, idle, error, done) with OSC 9;4 progress and a window title, so a tab or taskbar shows it. `[aw.terminal]` turns it off or on and sets the title.

## User stories

### User story 1
As a: user

I want to:
see in my terminal's tab or taskbar whether aw is working, waiting for my approval or done

So I can:
work in another tab and come back when aw needs me.

### User story 2
As a: user

I want to:
turn the sequences off, or change the title, in the manifest

So I can:
keep my own title or a terminal that misreads them clean.

## Implementation details
- **L0 `aw-data`**: `[aw.terminal]` (`RawTerminal`, `deny_unknown_fields`) parsed into `TerminalSettings { osc: OscMode, title: TitleTemplate }` on `Manifest` and `ResolvedManifest`. `TitleTemplate` checks its placeholders (`{state}`, `{manifest}`) when parsed and renders a title: placeholders expanded, a separator next to an empty `{state}` dropped, control characters removed, cut to 80 characters. `classify` reports a change as neutral. `vars` names `WT_SESSION`, `TERM_PROGRAM`, `TERM_FEATURES`, `VTE_VERSION`, `KITTY_WINDOW_ID`.
- **L1 `aw-engine`** (observe only): `SessionEvent::Activity(Activity)`, `Activity::{TurnStarted, TurnEnded, TurnFailed, Reading, Asking, Answered}`.
  - A route is marked when an output hook is linked into the driver's import (`HookKind::Output` joined by the driver), so only the driver's own calls count. `notify(turn-start | turn-end | error)` sends the activity before the call goes on.
  - The driver does not `notify(error)` for a completion's own failure: it arrives as `ModelEvent::Error` in the stream it renders. The marked `render` route inspects that stream (`Bridged::inspect`) and sends `TurnFailed`.
  - `aw:host/terminal.read_line` sends `Reading`; `read_key` sends `Asking` before it waits and `Answered` after.
  - The harness ignores activity, so goldens are unchanged.
- **L2 `aw-command`**: `terminal_state`:
  - `TerminalState`, `StateMachine` (deduplicated; a question saves the state it interrupts and goes back to it; an error holds until the next turn starts), `TerminalSupport::detect` (the environment table), `TerminalReporter::decide` and its signals: `TerminalSignal { state, progress, title: Vec<TitleChange> }` with the title pushed before the first set and popped when done.
  - `TerminalStates`, shared (`Rc<RefCell<…>>`) by the session's `Events` and the `Reloader`, which reports waiting around `ReloadApproval::approve` (reload and manifest-edit approvals) and decides again when a reload changes `[aw.terminal]`.
  - `RunFrontend::terminal_state(&TerminalSignal)` (default: nothing). `RunCommand` reports done after the session, on success and on error.
- **L3 `aw-cli`**: `osc` turns a signal into bytes and remembers what it changed; `reset_terminal()` undoes it and is called at the end of `run` on every path, the forced double Ctrl-C included. `StatusBlock::report` writes the bytes under the block's lock, and `set`, `begin_read`, `end_read` and the redraw thread now write while holding it too, so no two writes interleave.
- **L4 `aw`**: a panic hook calls `aw_cli::reset_terminal` before the default report.
- No WIT change, no component.

## UX
- See `aspec/uxui/cli.md`, Terminal state: the table of states and sequences, `[aw.terminal]`, and when `auto` writes.
- New code: AW0145 (usage), `[aw.terminal]` is not valid: an unknown `osc` mode, an unknown placeholder or an unclosed `{` in `title`. Fix: shows `osc = "auto"  # or "on" or "off"` and the placeholders.
- AW0146–AW0149 and AW0238–AW0239 are released unused. AW0237 was already taken (`suggest` denied, #41).

## Security
- Components still cannot write OSC: the sanitizer is unchanged. Activity comes only from the driver's marked output route and from host key and line reads.
- The title is the manifest's template and its name: expanded in L2, control characters (C0, C1, DEL, so ESC) removed and cut, so a manifest name cannot inject a sequence.
- The detection variables are read by the host only and never passed to components. aw sends no query to the terminal.

## Edge cases
- Ctrl-C during a turn ends it, and the terminal goes idle; Ctrl-C twice and a panic reset it from L3 and L4 without the session's teardown.
- `-p`, piped input, stderr not a terminal and `TERM=dumb` never write. `on` with an unknown terminal writes progress only (the title stack may not exist).
- An approval asked while a turn errored goes back to error when answered.
- A reload that changes `[aw.terminal]` resets the terminal and tells it again from the state it was in.

## Tests
- L0 unit: parsing, defaults, bad values with locations, unknown keys, neutral classification, title rendering.
- L1 (aw-test `agent.rs`): an approved tool turn reports `Reading, TurnStarted, Asking, Answered, TurnEnded, Reading`; a 401 reports `TurnFailed` after `TurnStarted`.
- L2 unit: state sequences, questions, errors, done once, the detection table, `decide` (no chat, piped stderr, `dumb`, `off`, `on`, `NO_COLOR` ignored), push and pop, empty title. AW0145 code and fix.
- L3 unit: exact bytes for each progress state and title change, and the reset.
- PTY (`WT_SESSION=1`): a turn with a gate approval writes push, working, paused, working, idle and the pop on exit; a failed turn writes error; Ctrl-C during a turn clears progress and the double Ctrl-C exit pops the title; an unknown terminal and `osc = "off"` write none. Existing `-p` and piped e2e snapshots are unchanged (no OSC).
- Not covered: a non-driver hook that calls an output hook sending no activity; there is no fixture of a non-driver hook importing output. The mark is on the link of the driver's import.

## Documentation
- `docs/02-chatting.md` (Your terminal's tab and title), `docs/03-manifests.md` (`[aw.terminal]`), `docs/08-error-reference.md` and `docs/07-command-reference.md` regenerated.
- `aspec/uxui/cli.md` (Terminal state), `aspec/architecture/grand-architecture.md` (L1–L4 notes).
