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
                             │ WIT · wit/aw-hooks, wit/aw-host
┌──────────────────── guest · guest/ ──────────────────────┐
│ aw-sdk, aw-sdk-macros                                    │
│ components: driver, input, context, model, tools, gate,  │
│             prompt, output, lifecycle, decide            │
└──────────────────────────────────────────────────────────┘
```

## Tenets
Every change upholds these.

1. **Minimal core.** If something can be a component, it is one. The host contains no model-provider code, no MCP, no tool implementations, no gate policy, no chat rendering and no agent loop. It provides only what a guest cannot: loading, linking, capability enforcement, limits, the `aw:host` interfaces, configuration, fetching, and the CLI around them.
2. **WIT is the only contract.** Host crates never depend on guest crates and guest crates never depend on host crates. The host knows components only as bytes identified by digest.
3. **Layers depend downward.** A layer exposes its API only to the layers above it. When a lower layer needs something from a higher one (progress output, an answer from the user, a confirmation), it takes a trait object the higher layer implements. Each layer is its own crate and lists only lower layers as dependencies, so Cargo enforces the rule.
4. **Frontends present; they never decide.** The frontend turns input into command options and renders outputs, progress and errors. Validation, defaults, precedence, error text and fixes live in Layer 2 and below.
5. **Typed objects over loose functions.** Build a value with everything it needs (`Thing::builder()…build()?`), then run it with the frontend it talks to (`thing.run_with_frontend(&mut impl ThingFrontend)`). Configure-time checks happen in `build()`; side effects happen in `run…`.
6. **Deny by default.** A component gets exactly the capabilities its manifest entry grants. Nothing (settings, commands, plugins, packaging, reloads) widens a grant. See `security.md`.
7. **Errors are designed.** Every failure a user can see is a typed error with a stable code, an exit-code class, a clear message, the manifest location when there is one, and a fix. Code reachable from user input or component behaviour never panics.
8. **Fast to change, fast to release.** Tests are quick and deterministic; slow coverage runs on a schedule. A release goes from decision to published, verified artifacts in under an hour.
9. **Ask, don't guess.** When it is unclear where something belongs or an issue leaves a real choice open, ask the developer and record the answer here.

## The agent model

- **Hooks.** Every step of the loop is a WIT interface with a default component behind it: `driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`, `lifecycle`, `decide`.
- **Stacks.** Hooks of one kind stack in manifest order. A middleware imports and exports the same interface; the host links import N to export N+1. A kind can have several named stacks, and a hook binds its imports to a named stack with `uses`.
- **State.** Conversation state lives in `aw:host/state`, never in component memory, so any hook can be swapped without losing the session.
- **Settings and commands.** A component declares settings (typed config keys) that can be exposed as CLI flags and as run-time slash commands such as `/model`, and may export `commands` for code-backed slash commands such as `/compact`. The host collects them into one command registry. Run-time changes apply at turn boundaries and never touch grants.
- **Skills and plugins.** Agent Skills are served by a component (`aw-skills`). Agent Plugins are manifest entries that the host expands into skills and MCP configuration; plugins can carry aw hooks under the `dev.prettysmart.aw` namespace.
- **Defaults.** Each release pins its default components by digest in the published-components table (`aw-data`), which the release workflow writes from the bytes it publishes to `ghcr.io/prettysmartdev/aw-<name>`. Defaults are verified against that table, so the lock file pins only the manifest's own entries. A manifest lists only what it adds or replaces. `AW_DEV_COMPONENTS` points a development build at locally built components instead, unpinned.
- **Threads.** An agent can run other agent loops, threads, concurrently: to delegate a task and get a summary back, to run background workers, or to hand the conversation to another agent. A thread runs only from an `[[agent]]` definition in the manifest (a named manifest, a path, or the parent's own manifest with an overlay). The host runs each thread as its own `Session` on the shared `Runtime`, with its own graph, state namespace and log stream, and offers them to hooks through `aw:host/threads`. Threads share nothing; messages carry what one passes to another. Delegation, background work and handoff are components built on that interface (a `task` tool in `aw-tools-agents`, the driver for handoff); grants follow `security.md` rule 14.
- **Code mode.** Running a script that calls many tools in one tool call is a tools middleware (`aw-tools-codemode`): an interpreter inside the component turns each scripted call into a `next` call down the tools stack after checking it with the gate stack it imports. It needs nothing from the host.
- **Packaging.** `awpkg` turns a manifest and its components into a single branded binary with frozen grants, and forks packaged agents through `extends`.

## Host layers

### Layer 0: data (`crates/aw-data`)
Values, file formats and resolution rules. No Wasmtime, no network, no terminal.

- `Manifest` and its parser, keeping TOML spans for errors; `[[hook]]`, `[[plugin]]`, `[[agent]]`, stacks, `uses`, permissions, limits, settings overrides, `extends`, `[aw.paths]`, `[aw.aliases]`, logging.
- `Lockfile` (`aw.lock`).
- `AwHome`: the aw home (`$AW_HOME`, else `~/.aw` if present, else the XDG base directories) and each role's override (flag, then `AW_*` variable, then manifest `[aw.paths]`, then default).
- `ManifestLocator`: `-m` → name → `$AW_MANIFEST` → `./aw.toml` → `manifests/default.toml`.
- `SourceRef` (`path`, `oci://`, `aw:<name>@<version>`, plugin references), `OciReference`, registry credentials (`AW_REGISTRY_AUTH`) and digests.
- `ComponentMetadata`: requested permissions and declared settings read from a component's custom sections.
- `Defaults` and `Components`: the release's default components and their digests from the published-components table, or a local build named by `AW_DEV_COMPONENTS`.
- On-disk formats: session store, JSONL log records, cache layout, plugin data directories, package bundles.
- `ResolvedManifest`: defaults, `extends` bases, plugins and overrides merged and validated, ready for the engine.

### Layer 1: engine (`crates/aw-engine`)
Mechanics, with no knowledge of how anything is presented. It reports progress and asks questions only through traits passed in from above.

- `Runtime`: the shared Wasmtime engine (WASI 0.3, epoch interruption, pooling where useful), with or without the Cranelift compiler.
- `ComponentStore`: fetch, verify against the lock, compile, and cache by digest and engine hash; reports through `FetchObserver`.
- `OciClient`: registry pulls, anonymous or with a token, with retries and resumable downloads into the content-addressed cache (`cache/blobs/sha256/`), every byte verified against its digest.
- `Graph`: stacks, named stacks, `uses`, host-linked trampolines, terminal defaults, and atomic replacement at turn boundaries for reloads.
- `Sandbox`: per-component preopens, HTTP allowlist, process allowlist, host-resolved secrets, memory caps and per-call deadlines.
- Host interfaces: `aw:host/state`, `aw:host/log`, `wasi:config`, `aw:host/process`, `aw:host/terminal`, `aw:host/commands`, `aw:host/model-stacks`, `aw:host/threads`.
- `Session`: one running agent (graph, state store, log, command registry, settings overlay), run with `session.run_with_frontend(&mut impl SessionFrontend)`. The frontend supplies terminal I/O and interrupts; the engine never touches the terminal. A thread is a nested `Session` its parent owns: state under `state/sessions/<id>/threads/<tid>/`, log records tagged with the thread, usage rolled up to the parent, and questions to the user routed through the parent's frontend, labelled with the thread.
- `harness`: the hook test harness (`Harness`, `run_case`, `Transcript`, `LiveModel`, a scripted terminal and the scripted ends that answer a hook's stacks). Runs one hook in-process against scripted neighbours; `aw test` and `aw inspect` are built on it.

### Layer 2: command (`crates/aw-command`)
What aw does, independent of how it is shown.

- `CommandCatalogue`: the single source of commands, subcommands, flags, environment variables and defaults, merged with the flags components declare. Frontends project from it: clap definitions, help, completions.
- One type per command (`RunCommand`, `InitCommand`, `AddCommand`, `CheckCommand`, `InspectCommand`, `LsCommand`, `UpdateCommand`, `CacheCommand`, `NewCommand`, `TestCommand`), built with everything it needs and run with its own frontend trait.
- `AwError`: the error taxonomy. Each variant carries a stable code, an exit-code class, a message, an optional manifest span and a fix. Exit-code mapping is an exhaustive `match`.
- First run: detecting that no manifest exists and driving setup through `InitFrontend`.

### Layer 3: frontend (`crates/aw-cli`)
Presentation and input only.

- Builds clap from the catalogue and turns argv into command options.
- Implements every frontend trait for a terminal: progress, spinners, prompts and pickers, colour, error rendering, TTY and plain modes, and the line editor behind `aw:host/terminal`.
- Holds no business strings, defaults or validation.

### Layer 4: binary (`crates/aw`)
`main()` installs logging and signal handling, builds the CLI frontend and runs it.

### Other host crates
- `crates/aw-test`: offline test support for `cargo test`. It re-exports `aw_engine::harness` and adds fakes and fixtures (a fake Anthropic API, temporary aw homes, the fixture components). It is only ever a dev-dependency: no shipped crate links it, and `xtask` rejects any other dependency on it.
- `crates/awpkg`: the packaging binary, a consumer of Layers 0–2 with its own frontend.
- `crates/xtask`: WIT, layer and skill checks, the published-components table and release tagging (`cargo xtask`).

## Guest side
- `guest/aw-sdk` and `guest/aw-sdk-macros` are the only way components touch WIT: one trait per kind, `Next<…>` for middleware, `#[aw::hook]`, `#[aw::tools]`, `#[aw::command]`, `#[derive(Settings)]`, `#[derive(Decide)]`, typed config with `Secret<T>`, `aw::log!`, `State<T>`, and provider helpers.
- `guest/components/<name>` holds one crate per default component, depending only on `aw-sdk` and ordinary crates. Their unit tests run natively in the crate; their golden transcript tests run the built components through `aw-test`, in `crates/aw-test/tests/`, because a guest crate cannot depend on a host crate.
- `guest/` is its own Cargo workspace with its own toolchain file and the `wasm32-wasip3` target.

## Where things go

| Thing | Place |
|---|---|
| Model provider, tool, renderer, gate, context strategy, loop shape | a component in `guest/components/` |
| Manifest field | `aw-data` (model, validation), `aw-engine` (behaviour), `aspec` |
| CLI command or flag | `CommandCatalogue` and a command type in `aw-command`; rendering in `aw-cli` |
| User-visible error | an `AwError` variant with code, class and fix |
| Host interface | `wit/aw-host` and `aw-engine`, with the reason it cannot be a component recorded in `wit.md` |
| Progress or a question deep in the engine | a trait in the lower layer, implemented in `aw-cli` |
| Delegation, handoff or other use of threads | a component calling `aw:host/threads`; agent definitions in `aw-data` |
| Scripted tool calls (code mode) | a tools middleware component; inner calls go through the gate stack |

## Layout

```
aw/
├── AGENTS.md, CLAUDE.md
├── aspec/
├── Cargo.toml              # host workspace
├── rust-toolchain.toml     # host toolchain
├── crates/
│   ├── aw-data/  aw-engine/  aw-command/  aw-cli/  aw/
│   └── aw-test/  awpkg/  xtask/
├── guest/
│   ├── Cargo.toml  rust-toolchain.toml
│   ├── aw-sdk/  aw-sdk-macros/
│   ├── components/aw-*/
│   └── fixtures/           # test-only components for host tests
├── wit/
│   ├── aw-hooks/  aw-host/
│   └── deps/
├── skills/                 # authoring skills, published as an Agent Plugin
├── docs/                   # user documentation
├── packaging/              # Homebrew formula template
├── .github/workflows/      # ci, nightly, release
└── Makefile
```
