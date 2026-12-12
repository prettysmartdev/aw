# Work Item: Feature

Title: Settings, flags and slash commands: `--model`, the `/model` picker, component commands
Issue: https://github.com/prettysmartdev/aw/issues/17

## Summary
- Components add flags and slash commands to `aw` without host code. A setting declared in a component's metadata becomes a flag (`--model`, `--effort`) and, when it may change at run time, a command (`/model`, `/effort`) and a `/set <hook>.<key>` target; the change applies at the next turn, with the conversation and the hook's state intact.
- A component exports `aw:hooks/commands` for code-backed commands such as `/compact` or a `/dream`-style command that submits a message; the input hook dispatches every slash line through one registry in the host (`aw:host/commands`).

## User stories

### User story 1
As a: user

I want to:
run `aw --model claude-sonnet-5-5`, or type `/model` in the chat and pick from a list

So I can:
change the model for one run, or mid-conversation, without editing my manifest.

### User story 2
As a: hook author

I want to:
mark config fields with `#[derive(aw::Settings)]` and write commands as methods under `#[aw::commands]`

So I can:
give my hook flags and slash commands with no host change and no hand-written metadata.

### User story 3
As a: user with two hooks that both want `--model`

I want to:
see the collision in `aw check`, and settle it with `[aw.aliases]`

So I can:
choose which hook owns the name instead of getting a silent winner.

## Implementation details
- **WIT** (`aw:*@0.1.0`, unreleased, changed in place): `aw:hooks/types` gains `command-spec`, `command-choice` and `outcome`; `aw:hooks` gains `interface commands { list, invoke }` with `world commands` in `aw:worlds`; `aw:host` gains `interface commands { list, run }`, imported by `world hook`. `commands` is not a kind: it joins no stack, and a commands-only component is valid.
- **L0 `aw-data`**: `settings` in `ComponentMetadata` (`RawSetting::validate`, AW0320); `settings.<key>` overrides and `[aw.aliases]` in the manifest; `aw_data::Settings` (declarations of a resolved manifest, flag and command ownership with collisions, aliases and reserved names, layered values default < config < flag < runtime, `config_for(hook)`); literal-only values (`is_reference`). The published-components table gains a settings column so default components' flags are known before download.
- **L1 `aw-engine`**: `commands::Registry` (built-ins as `Builtin` variants, setting commands, hook commands, the input hook's own; `/set`, pickers with `values = "models"` calling the hook's `model.models()`), `commands::TurnBoundary` (queued re-creations, applied when the driver's call to the input stack returns), `HookHandle::recreate` (new instance with new `wasi:config`; the old one stays if it fails), host `aw:host/commands` (`run` needs `terminal = true`), `Terminal::commands` so the line editor completes from the registry, `SessionEvent::Rejected(Rejection)`, `cached_metadata` for phase-1 flags. Harness: `Running::command`, `commands`, `settings`; case files take `command = "/..."`.
- **L2 `aw-command`**: `component_flags` (phase 1), `settings_of` (applies flags, maps errors), help section "From your manifest", `aw check` and `aw inspect` show settings, error codes and their docs.
- **L3 `aw-cli`**: two-phase parse (`parse(args, env)`): read the manifest with unknown flags dropped, then parse again with the component flags; the console's completions follow the registry.
- **Guest**: `aw-sdk` (`aw::commands::{Commands, CommandSpec, CommandChoice, Outcome, CommandInfo, CommandError, list, run}`), `aw-sdk-macros` (`#[derive(aw::Settings)]`, `#[aw::commands]`); `aw-model-anthropic` and `aw-model-openai` declare `model` and `effort`; `aw-context-compact` exports `/compact`; `aw-input-stdin` dispatches through the registry; `aw-output-cli` draws a one-line picker for long choice lists; new fixture `fixture-settings` built with `aw-sdk` on purpose.

## UX
- Help: "From your manifest:" lists each component flag with its doc, choices and hook, for `aw --help` and `aw run --help`.
- Chat: `/help` lists every command with its source; `/set` lists run-time settings; a change answers `llm.model is now X, from the next turn`; a setting command without a value toggles a `bool` setting and otherwise opens a picker with the current value marked (`/set <hook>.<key>` without a value always opens the picker).
- New codes: AW0133 unknown setting override, AW0134 flag or command collision, AW0135 invalid alias, AW0136 a setting or alias shadows a built-in, AW0137 the manifest tries to unlock a setting, AW0138 value of the wrong type, AW0139 a reference where a literal is required, AW0140 unknown setting, AW0141 locked setting (usage class); AW0227 re-creation failed, AW0228 a hook command failed, AW0229 ambiguous command (runtime class); AW0320 invalid setting declaration (integrity class).

## Security
- `security.md` rules 2 (settings and commands narrow or keep grants), 21 (settings are config and literal) and 22 (a command runs with its own hook's grants).
- A setting never touches permissions, limits, `uses`, kinds, source or name; re-creation reuses the hook's sandbox grants. `{ env = … }` in a flag or `/set` value is refused; `secret` settings are never flags, commands or runtime (the derive refuses `Secret<T>` at compile time). `runtime = false` locks; the manifest cannot unlock. Driver settings never change at run time.

## Edge cases
- A re-creation that fails (for example a granted directory removed) keeps the old instance and config and reports AW0227.
- A command name two hooks offer at run time needs `/<hook>:<name>` (AW0229); the registry never calls back into the hook that asked.
- `/etc/hosts: what is it?` is not a command and is sent as a message.
- An unknown `--flag value` in phase 1 drops the value with it; a switch takes `--flag=false`.
- Components from a registry that are not cached contribute no flags until fetched.

## Tests
- Unit: declaration parser and errors, collisions and aliases, precedence, literal-only, `Secret`, grant property test (`aw-data`); registry line parsing (`aw-engine`); flags and help (`aw-command`, `aw-cli`); derive and `#[aw::commands]` expansion (`aw-sdk-macros`); picker keys (`aw-output-cli`); input dispatch (`aw-input-stdin`).
- Harness and integration (`crates/aw-test/tests/settings.rs`): a `bool` setting's command alone toggles it, while `/set` alone and other types keep the picker; `/model`, `/effort` and a third-party setting change the next request with state and conversation intact; the `/model` picker from `models()`; `submit` and `choose`; refused values and failing commands; a failed re-creation keeps the old instance.
- PTY (`crates/aw/tests/pty.rs`): the `/model` picker with arrow keys; `--model` overrides config; `aw --help` lists component flags.

## Documentation
- `docs/manifest.md` (settings overrides, aliases, flags), `docs/chat.md` (commands, `/set`, pickers), `docs/writing-hooks.md` (settings and commands), `docs/wit.md`, `docs/errors.md` (generated); skills `aw-manifests`, `aw-input-hooks`, `aw-model-hooks`, `aw-context-hooks` (commands).
