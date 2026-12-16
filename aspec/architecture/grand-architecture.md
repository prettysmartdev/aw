# aw grand architecture

## Purpose
aw is a tiny core that runs agents built entirely from WASI components. The core stays small and trustworthy; everything else is a component that can be replaced, wrapped or stacked. This document defines how the codebase is structured so that it stays that way: what lives in the host, what lives in components, how the host is layered, and which rules every change follows.

## Concept
aw has two sides that meet only at WIT.

- **The host** (`crates/`) resolves configuration, fetches and verifies components, links and sandboxes them, and presents the CLI. It is layered so that presentation, behaviour and mechanics never mix.
- **The guest side** (`guest/`) holds the SDK and the default components. A component knows nothing about the host beyond the WIT world it targets.

```
┌───────────────────── host · crates/ ─────────────────────┐
│ L4  binary     aw           main()                       │
│ L3  frontend   aw-cli       terminal I/O and rendering   │
│ L2  command    aw-command   commands, catalogue, errors  │
│ L1  engine     aw-engine    Wasmtime, graph, sandbox,    │
│                             host interfaces, OCI         │
│ L0  data       aw-data      manifests, locks, paths,     │
│                             resolution, formats          │
└────────────────────────────┬─────────────────────────────┘
                             │ WIT · wit/aw-hooks, aw-host, aw-worlds
┌──────────────────── guest · guest/ ──────────────────────┐
│ aw-sdk, aw-sdk-macros, aw-provider-anthropic, -openai    │
│ components: driver, input, context, model, tools, gate,  │
│             prompt, output                               │
└──────────────────────────────────────────────────────────┘
```

## Tenets
Every change upholds these.

1. **Minimal core.** If something can be a component, it is one. The host contains no model-provider code, no MCP, no tool implementations, no gate policy, no chat rendering and no agent loop. It provides only what a guest cannot: loading, linking, capability enforcement, limits, the `aw:host` interfaces, configuration, fetching, and the CLI around them. Capability enforcement includes routing every tool call through the configured gates (`security.md` rule 9): the host decides nothing about a call, it only guarantees the gates are consulted, so this is enforcement, not gate policy. Where minimal core and security conflict, security wins: a boundary a component could skip is not a boundary, so the host enforces every one (`security.md` rule 25).
2. **WIT is the only contract.** Host crates never depend on guest crates and guest crates never depend on host crates. The host knows components only as bytes identified by digest.
3. **Layers depend downward.** A layer exposes its API only to the layers above it. When a lower layer needs something from a higher one (progress output, an answer from the user, a confirmation), it takes a trait object the higher layer implements. Each layer is its own crate and lists only lower layers as dependencies, so Cargo enforces the rule. Layers 0 to 2 may use any layer below them; the frontend uses only Layer 2 and the binary only the frontend, so presentation never reaches past the commands to the engine or the data model. `cargo xtask layers` enforces exactly this table (see Guest side).
4. **Frontends present; they never decide.** The frontend turns input into command options and renders outputs, progress and errors. Validation, defaults, precedence, error text and fixes live in Layer 2 and below.
5. **Typed objects over loose functions.** Build a value with everything it needs (`Thing::builder()…build()?`), then run it with the frontend it talks to (`thing.run_with_frontend(&mut impl ThingFrontend)`). Configure-time checks happen in `build()`; side effects happen in `run…`.
6. **Deny by default.** A component gets exactly the capabilities its manifest entry grants. Nothing (settings, commands, plugins, packaging, reloads) widens a grant. See `security.md`.
7. **Errors are designed.** Every failure a user can see is a typed error with a stable code, an exit-code class, a clear message, the manifest location when there is one, and a fix. Code reachable from user input or component behaviour never panics.
8. **Fast to change, fast to release.** Tests are quick and deterministic; slow coverage runs on a schedule. A release goes from decision to published, verified artifacts in under an hour.
9. **Ask, don't guess.** When it is unclear where something belongs or an issue leaves a real choice open, ask the developer and record the answer here.

## The agent model

- **Hooks.** Every step of the loop is a WIT interface with a default component behind it: `driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`. The driver assembles each assistant message; `output` only observes, showing completions as they stream and the session's events (turns, tool activity, errors) through `notify`.
- **Tool calls and gates.** Every `tools.call` that enters the tools stack, from the driver or any other hook, goes through the host's route, which calls the gate stack the caller's `uses` binds (else the main one) and forwards the call only on `allow` (`security.md` rule 9). The gates hold all the policy (asking the user, allowlists, `allowed-tools`); the host only refuses a call to a tool the stack does not list, a gate's rewrite to another tool, and any `tools.call` from a hook that joins `gate`, `prompt` or `output` but not `tools`. A tools middleware passes down ungated only the call it was given. The driver never calls `gate.check` itself; it sees a refused call as `denied`. A refusal of another hook's call is logged and reaches the output stack as refused tool activity naming the hook.
- **Entries and instances.** A manifest entry is one component instance. Its kinds come from the component's exports: it joins the stack of every kind it exports, and its optional `kind` narrows that set. The default `ui` entry is `aw-output-cli` serving both `output` and `prompt` from one instance, so the two never write over each other on the terminal.
- **Stacks.** Hooks of one kind stack in manifest order. A middleware imports and exports the same interface; the host links import N to export N+1. A kind can have several named stacks, and a hook binds its imports of other kinds to a named stack with `uses`; its imports of a kind it joins always go to the next hook of its own stack.
- **State.** The conversation lives in `aw:host/conversation` and each hook's own values in `aw:host/state`, never in component memory, so any hook can be swapped without losing the session. State is scoped per hook; the conversation is shared, read by every hook and written by the driver and hooks granted `conversation = "write"`.
- **Names and layers.** A hook's name is unique in its manifest and scopes its state. `:` is reserved: a plugin's hooks are named `<plugin>:<hook>`, so a plugin hook never takes the place of a default or a manifest hook by accident. Hooks come from one ordered stack of layers, resolved in `aw-data` (`aw_data::layers`): the release's defaults, `extends` bases, plugins, the manifest, agent overrides and run-time settings, lowest first. Each layer adds hooks above those below; it replaces one below only with `replace = true` on an entry of the same name, which keeps the replaced hook's place, and it drops hooks below with `[aw] remove = ["name", …]`. A name already used below without `replace` is an error (AW0118), as is replacing or removing a name nothing below has (AW0119). Plugins only add; a user's layer replaces or removes a plugin hook by its full name. Every layer above the manifest uses the same two syntaxes. Today the stack holds the defaults, plugins and the manifest; `extends` bases (planned, #10) and agent overrides (planned, #20) join it at the places above when they are built, through the same merge. Run-time settings are not hooks: they are an overlay on the config of hooks already resolved, held in memory by `aw_data::Settings`, and never add, replace or remove a hook.
- **Settings and slash commands.** A setting is a typed config key a component declares in its metadata (`wit.md`); `aw_data::Settings` merges, lowest first, its declared default, the manifest's `config`, a flag and a run-time change, and settles which hook owns each flag and command name (collisions and `[aw.aliases]`). The host's line editor returns lines as typed, and the input hook dispatches slash commands through `aw:host/commands`: the engine's `Registry` (`aw_engine::commands`) routes a line to a host built-in (`/set`), a setting's command (`/model`, `/effort`), or a hook that exports `aw:hooks/commands` (`/compact`), and the input hook answers its own (`/help`, `/quit`). A built-in is one `Builtin` variant (`/set`, `/reload`), so adding one touches only that enum and its handler. A changed setting is queued on the engine's `TurnBoundary`, which applies it when the driver's call to the input stack returns (`wit.md` rule 10). For a driver setting, it updates the running driver's config store. Other hooks get a new instance and keep the old one if the new one cannot start. No setting or command touches a grant (`security.md` rules 21 and 22). Component flags reach `aw` in two phases: Layer 2 reads the flags the manifest's hooks declare (`component_flags`, from local, cached or published metadata) and the frontend parses again with them.
- **Status lines.** A hook granted `status = N` keeps up to N lines on screen through `aw:host/status`, in a slot of its own, slots ordered as in the manifest. The engine checks the grant, counts the lines and strips control characters; the frontend draws them under the input while the user types and under the spinner during a turn, cuts them to the width and coalesces redraws, and draws nothing without a terminal. `aw-status-usage`, a published component the user adds (granted `status = 1`; not a default), keeps one line with the provider and the model and, when `show_usage` is on, the session's tokens, cache and cost and the context fill: output middleware that observes completions' `usage` and asks the model stack's `models()` once for context windows and prices.
- **Suggestions and queued lines.** Layer 2's `ChatTerminal` holds two queues. The first is a one-slot queue for a suggested next message: `aw:host/terminal.suggest` from a hook granted `suggest = true` (checked, sanitised to one plain line of at most 200 characters and dropped without a chat by the engine) and the host's own first-run onboarding (`FirstRunCommand` queues `ONBOARDING_SUGGESTION` through `RunCommand::suggestion`) go into it, the last one wins, and the next `read_line` that reads takes it and hands it to the frontend's `Console::read_line` as `LineStart::Suggested`. The second holds the lines the user sends during a turn. In a chat, `Terminal::turn_started`, called synchronously when the engine observes the driver’s `turn-start`, opens the frontend's `Console::turn_input` on `TurnStarted`; each line sent through its `TurnSink` joins the queue, and `Console::queued` tells the frontend what to show. `Terminal::read_line` is the boundary for both: it stops the turn input first, keeping the text typed and not sent, then, when a line is queued, returns it at once without a console read, drops the pending suggestion (a suggestion belongs to the read it was made for) and tells the frontend the line was `taken`. The same queue answers the engine's `Terminal::queued`, `take_queued` and `line_queued`, from which an input hook answers `input.take-waiting` and `input.waiting` (`wit.md` rule 10); lines a hook takes are `taken` too. A Ctrl-C that stops the turn (`TurnSink::interrupt` at an empty input row, `Interrupted` from a question, or a signal, seen through `Interrupts::new_turn`) and a synchronous `Terminal::turn_failed` notification give the queue back: the lines still queued, and those sent after, can no longer be taken, and the next read starts as `LineStart::Text` with the unsent text, then those lines, oldest first, joined with newlines, so nothing more goes out until the user presses Enter. Lines a hook already took are part of the conversation and are not given back. A read answered from the queue is not idle: `Events` skips its `Reading`, and the `TurnEnded` before it, so the terminal state goes from working to working. Outside a chat (`-p`, piped stdin, `-s`) no turn input starts, the queue stays empty and `line_queued` never completes. The frontend only draws the suggestion, the input row and the queued lines and binds their keys; it never decides what is suggested, queued or taken, and never interprets a queued slash command, which the input hook dispatches at the boundary like any other line.
  The engine calls `Terminal::turn_started` and `Terminal::turn_failed` before forwarding the observed events, so opening the row and restoring the queue cannot race the next read or delayed presentation events. `ChatTurns` filters those asynchronous events only for terminal state reporting.
- **Skills and plugins.** Agent Skills are served by one component, `aw-skills`, which needs nothing from the host but `fs` grants (`{home}` for `~/.agents/skills`): its context hook lists the skills and keeps active skills' instructions in the system prompt (so compaction never drops them), its tools hook offers `skill_activate` and `skill_read`, its gate optionally honours `allowed-tools`, and its commands, listed live through `aw::export_commands!`, are `/skills` and one `/<skill>` per skill. Agent Plugins (1.0.0) are `[[plugin]]` manifest entries that `aw-data` (`aw_data::plugin`, `ResolvedManifestBuilder`) reads and expands into a plugin layer: `<plugin>:skills` (`aw-skills`, context and tools only), `<plugin>:mcp` (`aw-mcp` with `plugin = { root, data }`, which resolves `./` commands, expands `${PLUGIN_ROOT}`/`${PLUGIN_DATA}` and sets both) and the plugin's own hooks under `extensions["dev.prettysmart.aw"].hooks`, whose grants come only from the entry's `hooks.<name>`. A broken part becomes a warning on the resolved manifest; a broken `plugin.json` is an error. The lock pins each plugin by a tree digest of its files, checked by the engine before components load. See `docs/03-manifests.md` (`[[plugin]]`).
- **Web access.** The host learns only a grant syntax and an address check that every HTTP-using hook benefits from: pattern grants (`*.example.com:443`, `*:443`, `example.com:*`) and `schemes` in `aw-data`'s `HttpGrant` and `Permissions`, and in `aw-engine` (`sandbox::HttpPolicy`, `net`) a send that checks the scheme and the grant, resolves the name once, refuses addresses that are not public unless the host is granted by name, and connects to the checked address with TLS for the original name. `schemes` takes only `http`; `aw-tools-fetch` reads `file:` URLs through `wasi:filesystem`, so its `fs` grants bound them, and decodes `data:` URLs without any grant (`security.md` rule 6). Everything else, `fetch`, `download`, HTML to Markdown, redirects, `allow`/`deny`, methods and secret headers, is the `aw-tools-fetch` component, published but not a default; its `allow`, `deny` and `methods` narrow its grants as policy and grant nothing.
- **Model setup.** A model component declares how to set it up in its metadata (`setup` presets: provider, model config key, suggested models, key variable, endpoint, grants) and can list its backend's models through `model.models()`. `aw init` and `aw add` read the presets and ask the component for its models through Layer 1's `ModelCatalog`, which runs it sandboxed with exactly the preset's grants; the host has no table of providers and probes nothing. The release copies the presets of its default model components into the published-components table, pinned with their digests, so first-run setup reads them without fetching. The table also carries each published component's one-line description (its crate's `description`), exported kinds and requested grants, which `aw:host/manifest.available` lists (`Components::available`). First-run setup asks whether to add `aw-tools-manifest`, writing it with `manifest = true` into the new manifest, not into the defaults.
- **Defaults.** Each release pins its default components by digest in the published-components table (`aw-data`), which the release-components workflow writes from the bytes it publishes to `ghcr.io/prettysmartdev/aw-<name>` and `make release` commits before tagging, so a tagged commit pins exactly what its binaries load. Defaults are verified against that table, so the lock file pins only the manifest's own entries. A manifest lists only what it adds or replaces. `AW_DEV_COMPONENTS` points a development build at locally built components instead, unpinned.
- **Packaging** (planned: #9, #10). `awpkg` turns a manifest and its components into a single branded binary with frozen grants, and forks packaged agents through `extends`.

## Host layers

### Layer 0: data (`crates/aw-data`)
Values, file formats and resolution rules. No Wasmtime, no network, no terminal.

- `Manifest` and its parser, keeping TOML spans for errors; `[[hook]]`, stacks, `uses`, permissions, limits, `[aw] remove`, `[aw.paths]` and logging. `settings.<key>` overrides and `[aw.aliases]`. `[[plugin]]`. Planned: `[[agent]]` (#20) and `extends` (#10); until then the parser refuses them as unknown fields.
- `Lockfile` (`aw.lock`).
- `AwHome`: the aw home (`$AW_HOME`, else `~/.aw` if present, else the XDG base directories) and each role's override (flag, then `AW_*` variable, then manifest `[aw.paths]`, then default).
- `ManifestLocator`: `-m` → name → `$AW_MANIFEST` → `./aw.toml` → `manifests/default.toml`.
- `SourceRef` (`path`, `oci://`, `aw:<name>@<version>`; `oci://` plugins are a follow-up to #19), `OciReference`, registry credentials (`AW_REGISTRY_AUTH`) and digests.
- `ComponentMetadata`: the metadata format version, aw version requirements, requested permissions, model `setup` presets (`ModelSetup`, which works out a preset's config, grants and endpoint) declared slash `commands` and `settings`, read from a component's custom sections.
- `Settings`: every declared setting of a resolved manifest, the flag and command each owns, its value in each layer, and the config each hook runs with.
- `vars`: the name of every environment variable aw reads, defined once.
- `Defaults` and `Components`: the release's default components and their digests from the published-components table, or a local build named by `AW_DEV_COMPONENTS`.
- On-disk formats: the session store (`session`: per-hook state files; the conversation as an append-only `conversation.jsonl` with a version header, its blobs in `blobs/<sha256>`, and the session's exclusive `lock`), JSONL log records and the cache layout; plugin data directories (`<data>/plugins/<name>`) and package bundles (planned, #9).
- `layers`: the ordered layer stack and its one merge (add, `replace = true`, `remove`), used by every source of hooks.
- `manifest::edit`: structured edits of a manifest file (add, remove, move or bind a hook; set or unset a config key; replace its permissions or limits) written with `toml_edit`, keeping comments and order; `aw add` and `aw:host/manifest` write through it. `manifest::ManifestHistory` and `ManifestLock`: the numbered backups of the edits a hook made (`<state>/manifest-history/`) and the exclusive lock an edit holds on the file.
- `manifest::classify`: a pure comparison of two resolved manifests for reloads: its class (narrowing, neutral, widening), one line per capability gained or lost, what happens to each hook, what needs a restart, and the file's unified diff (`security.md` rule 23).
- `ResolvedManifest`: the defaults, plugins and the manifest merged through `layers` and validated, ready for the engine; `extends` bases and overrides (planned: #10, #20) will merge through the same function.
- The manifest's `[aw] requires` and the metadata's `requires`, checked against aw's own version before anything else in the file.

### Layer 1: engine (`crates/aw-engine`)
Mechanics, with no knowledge of how anything is presented. It reports progress and asks questions only through traits passed in from above.

- `Runtime`: the shared Wasmtime engine (WASI 0.3, epoch interruption) with the Cranelift compiler. Planned: the pooling allocator where it helps (no issue yet), and a build without Cranelift that loads only precompiled components (#8).
- `ComponentStore`: fetch, verify against the lock, compile, and cache by digest and engine hash; reports through `FetchObserver`. It also prunes and cleans its own cache.
- `ModelCatalog` (`EngineCatalog`): lists a model component's models by running one entry, sandboxed with exactly that entry's grants, and calling `model.models()`.
- `OciClient`: registry pulls, anonymous or with a token, with retries and resumable downloads into the content-addressed cache (`cache/blobs/sha256/`), every byte verified against its digest.
- `Graph`: stacks, named stacks, `uses`, host-linked trampolines and terminal defaults, and the tools route, which sends every `tools.call` entering the tools stack through the gates first (`security.md` rule 9). Routes between hooks are looked up at call time, so a reload (`Graph::reconfigure`) links and starts only new and changed hooks, then swaps every route together at a turn or step boundary. Unchanged hooks keep their instance and pre-linked component.
- `Sandbox`: per-component preopens, HTTP allowlist, process allowlist, host-resolved secrets, memory caps (linear memories and tables) and per-call compute deadlines (`security.md` rule 7).
- Host interfaces: `aw:host/state`, `aw:host/conversation`, `aw:host/log`, `wasi:config`, `aw:host/process`, `aw:host/terminal`, `aw:host/status`, `aw:host/commands`, `aw:host/manifest` (checks the `manifest` grant and hands each call to the session's frontend through `SessionFrontend::manifest`, then logs the applied batch), `aw:host/stdio` (checks the `stdio` grant, then stdio mode in the terminal's `TerminalInfo`, and hands lines to and from the frontend's terminal).
- `Registry` and `TurnBoundary` (`commands`): the session's slash commands (built-ins `/set` and `/reload`, setting commands, hook commands), the queue of hooks to re-create with new config when the turn ends, and the queued reload (`TurnBoundary::reload`, whatever triggered it).
- `Session::reconfigure`: swaps a running session's graph for a reloaded manifest's at a turn or step boundary, keeping the conversation, every hook's state and the run-time settings of hooks still there; a hook that cannot link or start, or a changed driver, leaves the old graph untouched. At a boundary with a reload queued, the session tells its frontend (`SessionFrontend::reload`) which boundary it reached. A reload deferred at a step stays queued for the turn boundary.
- `Session`: one running agent (graph, state store, conversation, log, status board), run with `session.run_with_frontend(&mut impl SessionFrontend)`. The frontend supplies terminal I/O and interrupts; the engine never touches the terminal.
- Session activity (`SessionEvent::Activity`): the engine observes, and only observes, what the terminal state is made of: the driver's calls to the output stack's `notify` (`turn-start`, `turn-end`, `error`) and `ModelEvent::Error` in the stream it renders, marked on the driver's own import so no other hook can fake them, and `aw:host/terminal` line and key reads (`Reading`, `Asking`, `Answered`). Activity goes through the session's event channel; it adds no WIT.
- `harness`: the hook test harness (`Harness`, `run_case`, `Transcript`, `LiveModel`, a scripted terminal and the scripted ends that answer a hook's stacks). Runs one hook in-process against scripted neighbours; `aw test` and `aw inspect` are built on it.

### Layer 2: command (`crates/aw-command`)
What aw does, independent of how it is shown.

- `CommandCatalogue`: the single source of commands, subcommands, flags, environment variables and defaults. Frontends project from it: clap definitions and help. The flags components declare are not in it: Layer 2 computes them from the manifest (`component_flags`), and help shows them under "From your manifest". Planned: shell completions (no issue yet).
- One type per command (`RunCommand`, `InitCommand`, `AddCommand`, `CheckCommand`, `InspectCommand`, `LsCommand`, `UpdateCommand`, `CacheCommand`, `NewCommand`, `TestCommand`), built with everything it needs and run with its own frontend trait.
- `AwError`: the error taxonomy. Each variant carries a stable code, an exit-code class, a message, an optional manifest span and a fix. Exit-code mapping is an exhaustive `match`.
- First run: detecting that no manifest exists and driving setup through `InitFrontend`.
- `UsageError`: what is wrong with a command line, typed by the frontend's parser and worded here, with the choices a value takes checked from the catalogue.
- `Command`: the parsed invocation, built into its command type and run through one dispatch, `Command::run_with_frontend`, with `HelpCommand` for help and version text.
- Component flags (`component_flags`) and the settings a run starts with (flags applied, collisions reported), and the slash-command list a frontend completes from.
- Line-editor settings (history size and place) and every label a frontend shows.
- Reloads (`reload`): the watcher on the manifest and its lock, `SIGHUP` and `/reload` queue a reload; at a turn or step boundary Layer 2 resolves the file and classifies it (`aw_data::manifest::classify`). It defers any batch that requires the turn boundary and checks again after fetching if the hook kinds were unknown. For a widening reload it asks through `ReloadApproval` (implemented by the frontend) before fetching from a new place. Without a chat it refuses widening (AW0230). It prepares the components and hands the manifest to `Session::reconfigure` when the batch can apply.
- Terminal state (`terminal_state`): `TerminalReporter::decide` reads `[aw.terminal]`, the environment and whether the run is a chat with stderr on a terminal, and says whether the terminal is told; a `StateMachine` turns session activity and the `Reloader`'s approvals into working, waiting, idle, error and done, and each change goes to the frontend as a `TerminalSignal` (progress and title changes, the title expanded and stripped here) through `RunFrontend::terminal_state`. `RunCommand` reports done after the session on every path.
- Stdio mode (`-s`): `RunCommand` asks the frontend for `RunFrontend::stdio_mode` before anything is shown, and runs a live session on `ChatTerminal::stdio`: no chat, terminal writes to the status stream (stderr), terminal reads at end of input, and `aw:host/stdio` lines through `Console::read_data_line` and `write_data_line`. A SIGTERM or a first Ctrl-C stops the session cleanly (the turn in flight is interrupted, then stdin reads as ended); a second Ctrl-C exits. `jsonl` words aw's own diagnostics as JSONL log records for the frontend to print. `-s` conflicts with `-p` through `FlagSpec::conflicts`, checked in `usage::check`.
- Manifest edits (`edits`, on the `Reloader`): answers `aw:host/manifest`. Under the file's lock, over the text the session runs or the last edit wrote, it makes the edits (`aw_data::manifest::edit`), refuses edits of the caller's own entry or of any entry holding `manifest`, then stages them as a reload does (classify, `ReloadApproval`, prepare and pin), writes the file and lock atomically with a history backup, records the bytes so the watcher does not see them as a new change, and queues `TurnBoundary::reload`. A reload of staged edits that fails at the boundary puts the file and lock back.

### Layer 3: frontend (`crates/aw-cli`)
Presentation and input only.

- Builds clap from the catalogue and turns argv into an `Invocation`; clap's own errors become `UsageError` values, never clap text. Exposes `run(args, env, interrupts)`.
- Implements every frontend trait for a terminal: progress, spinners, prompts and pickers, colour, error rendering, TTY and plain modes, the line editor behind `aw:host/terminal`, and the reload approval prompt (`ReloadApproval`).
- The line editor has two forms. At the prompt, a rustyline editor built for each line and run in `spawn_blocking`, which holds the SIGINT handler only while it reads; it keeps history, completion, the suggestion as a placeholder and `LineStart::Text` as initial text (`readline_with_initial`). During a chat turn, when stdin and stderr are terminals, a small crossterm input row (`turninput`, behind `Console::turn_input`): raw mode on, a key-reader thread, and the row and the queued lines drawn by `StatusBlock` under the streamed text and above the status lines, in the same erase-and-redraw under one lock as every write, with `\n` written as `\r\n` while raw. Raw mode turns Ctrl-C into a key, so the row calls `TurnSink::interrupt` at an empty row and clears the row otherwise. A question (`read_key`, pickers, `StatusBlock::hold`) hides the row and takes every key until it is answered, then the row comes back with its text. `TurnInput::stop` joins the reader, erases the row and leaves raw mode before rustyline starts, and `reset_terminal` restores the terminal on every exit of `run` and from the panic hook. A queued slash command's summary comes from the commands Layer 2 gives the console (`Console::commands`), never from text of the frontend's own.
- In stdio mode, `StdioConsole` reads stdin and writes stdout line by line for `aw:host/stdio` (lines over the limit or not UTF-8 are skipped and reported), and errors, notices and status lines go to stderr as the JSONL records Layer 2 words.
- Turns a `TerminalSignal` into OSC bytes (`osc`), written under the status block's lock so they never land inside a redraw, and remembers what it changed so `reset_terminal` puts the terminal back on every exit of `run`.
- Holds no business strings, defaults or validation.

### Layer 4: binary (`crates/aw`)
`main()` captures the process environment, owns the async runtime and signal handling (Ctrl-C; `SIGHUP` on Unix, which reloads the manifest; and `SIGTERM`, which ends a stdio session cleanly and otherwise exits as a second Ctrl-C does; all through the `Interrupts` it passes down), and runs the CLI frontend. It installs no logger: sessions log through the engine's session log. Its one panic hook calls `aw_cli::reset_terminal` before the default report, so a panic leaves no progress or title behind.

### Other host crates
- `crates/aw-test`: offline test support for `cargo test`. It re-exports `aw_engine::harness` and adds fakes and fixtures (a fake Anthropic API, temporary aw homes, the fixture components). It is only ever a dev-dependency: no shipped crate links it, and `xtask` rejects any other dependency on it.
- `crates/awpkg` (planned, #9): the packaging binary, a consumer of Layers 0–2 with its own frontend.
- `crates/xtask`: WIT, layer and skill checks and the published-components table (`cargo xtask`).
- `scripts/`: the release command behind `make release` (`release.sh`) and the small shell helpers it shares with the release workflows.

## Guest side
- `guest/aw-sdk` and `guest/aw-sdk-macros` are the only way components touch WIT: one trait per kind, `Next<…>` for middleware, `#[aw::hook]` (with `permissions(…)`, `setup(…)` and `commands(…)` for the metadata) and `#[aw::tools]` (with `permissions(…)`), `#[derive(aw::Settings)]` and `#[aw::commands]` with `aw::commands::{Outcome, run, list}`, typed config with `Secret<T>`, `aw::log!`, `State<T>`, `aw::terminal` (with `aw::terminal::Style`, which writes only the styling and line redraws the host keeps), `aw::status`, `aw::driver::render` to assemble a completion, and the HTTP and server-sent-event helpers providers build on (`aw::http`, `aw::sse`, `aw::provider`). The SDK owns its types (`#[non_exhaustive]`, with builders) and converts them to the generated bindings at the boundary; it re-exports no generated type.
- `guest/aw-provider-anthropic` and `guest/aw-provider-openai` are the provider clients, outside the SDK so a hook that calls no provider does not carry them and a provider can change without an SDK release. They depend only on `aw-sdk` and ordinary crates.
- `guest/components/<name>` holds one crate per default component, depending only on `aw-sdk`, the provider clients and ordinary crates. Their unit tests run natively in the crate; their golden transcript tests run the built components through `aw-test`, in `crates/aw-test/tests/`, because a guest crate cannot depend on a host crate.
- `guest/fixtures/<name>` holds test components. Most use `wit-bindgen` directly and no workspace crate to test the contract. `fixture-settings` and `fixture-step-driver` exercise the SDK end to end.
- `guest/` is its own Cargo workspace with its own toolchain file and the `wasm32-wasip3` target.
- `cargo xtask layers` checks both workspaces against this document: host crates by the layer table (`aw-data` uses no workspace crate, `aw-engine` only `aw-data`, `aw-command` `aw-data` and `aw-engine`, `aw-cli` only `aw-command`, `aw` only `aw-cli`, `aw-test` `aw-data` and `aw-engine`, `xtask` none), guest crates by place (`aw-sdk-macros` uses no workspace crate, `aw-sdk` only the macros, providers only `aw-sdk`, components `aw-sdk` and providers; only `aw-sdk` and fixtures use `wit-bindgen`), and neither side on the other, by name or by path. Dev-dependencies follow the same rules; the one exception is `aw-test`, which host crates may use from their tests.

## Where things go

| Thing | Place |
|---|---|
| Model provider, tool, renderer, gate, context strategy, loop shape | a component in `guest/components/` |
| Manifest field | `aw-data` (model, validation), `aw-engine` (behaviour), `aspec` |
| CLI command or flag | `CommandCatalogue` and a command type in `aw-command`; rendering in `aw-cli` |
| User-visible error | an `AwError` variant with code, class and fix |
| Host interface | `wit/aw-host` and `aw-engine`, with the reason it cannot be a component recorded in `wit.md` |
| Progress or a question deep in the engine | a trait in the lower layer, implemented in `aw-cli` |

## Layout

```
aw/
├── AGENTS.md, CLAUDE.md, README.md, LICENSE
├── aspec/
├── Cargo.toml, Cargo.lock  # host workspace
├── rust-toolchain.toml     # host toolchain
├── clippy.toml, rustfmt.toml
├── .cargo/config.toml      # AW_DEV_COMPONENTS for cargo run and cargo test
├── crates/
│   ├── aw-data/  aw-engine/  aw-command/  aw-cli/  aw/
│   └── aw-test/  xtask/    # awpkg/ is planned (#9)
├── guest/
│   ├── Cargo.toml  Cargo.lock  rust-toolchain.toml
│   ├── aw-sdk/  aw-sdk-macros/  aw-provider-anthropic/  aw-provider-openai/
│   ├── components/aw-*/
│   └── fixtures/           # test-only components for host tests
├── wit/
│   ├── aw-hooks/  aw-host/  aw-worlds/
│   └── deps/
├── examples/               # example manifests, run by the end-to-end tests
├── skills/                 # authoring skills, published as an Agent Plugin
├── .agents/skills/         # skills for working on this repository, such as release-prep
├── plugin.json             # the Agent Plugin manifest of skills/
├── docs/                   # user documentation
├── scripts/                # the release command and its helpers
├── .github/workflows/      # ci, nightly, release-components, release
├── .gitignore
└── Makefile
```
