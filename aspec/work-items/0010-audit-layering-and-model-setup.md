# Work Item: Task

Title: Architecture audit, part 2: model setup from component metadata, and layering fixes
Issue: none; from an architecture audit of `main` (follows 0009). Compatible with #17 and #12.

## Summary
- Setting up a model no longer depends on a table of providers in the host. A model component says how to set it up in its metadata (`setup` presets) and lists the models its backend offers through a new `model.models()` function. `aw init`, `aw init --model <source>` and `aw add` read the presets, list live models in a sandbox with only the preset's grants, and fall back to the suggested models. Ollama is no longer probed.
- Layering fixes from the audit: slash commands come from the input hook's metadata, the command line's errors are typed and worded in Layer 2, `--version` comes from the catalogue, every environment variable is named once, L4 owns the runtime and Ctrl-C, one dispatch runs every command, and several errors are split so each code means one thing.

## User stories

### User story 1
As a: user

I want to:
run `aw` for the first time, or `aw add` a model component, and pick from the models my key can actually use

So I can:
set up an agent without reading the component's docs or editing config by hand.

### User story 2
As a: hook author

I want to:
declare `setup(…)` presets and slash `commands(…)` in `#[aw::hook]`, and implement `models()`

So I can:
publish a model or input hook that aw sets up and completes like its own.

### User story 3
As a: user

I want to:
see a clear error when I mistype a flag, and have `aw cache`, `aw inspect` and `aw test` use the paths my manifest sets

So I can:
fix mistakes from the message alone and keep aw's files where I put them.

## Implementation details
- WIT (`aw:hooks@0.1.0`, unreleased, changed in place): `record model-info { id, label, ext }` and `model.models: async func() -> result<list<model-info>, hook-error>`; `aw.context-window` and `aw.pricing` reserved in its `ext`. Ends: the model end answers `unsupported`; middleware links pass it on; the harness can call it (`[[call]] models = true`).
- `aw-data`: `setup.rs` (`ModelSetup`, `SetupKey`, `SetupEndpoint`, `Endpoint`, `InvalidEndpoint`, `CommandDecl`), validated in `ComponentMetadata` with designed errors; `vars.rs` names every environment variable once; the published-components table carries each default model component's presets (JSON) next to its digest; `Defaults::published_setup`, `STARTER_MODELS`; `merged_names` for collision checks; `lock_path`; real spans for lock errors; `Layer::user` takes only user kinds; metadata `env` names validated.
- `aw-engine`: `ModelCatalog` trait and `EngineCatalog`, which runs one entry as a one-entry manifest in a scratch state directory, sandboxed with exactly the entry's grants; `ComponentStore::prune/clean`; `EngineError::Read`; `NamedKey` for `Key::Named`.
- `aw-command`: `models.rs` (offer, rank, list with a 30 s deadline, merge recommended first, at most 20); `init.rs` rewritten on presets and `ModelCatalog`, with `--model <source>` (the static provider table and the Ollama probe are gone); `aw add` sets model hooks up from presets and checks name collisions through the layer merge before asking anything; `UsageError` (AW0500) for every command-line mistake, with choices checked from the catalogue; `HelpCommand` and `Command::run_with_frontend`, the one dispatch; the catalogue gains `--version`/`-V`, `aw init --model` and an `env_vars` table rendered into `docs/commands.md`; slash-command registry (`SlashCommands`) from the main input stack's metadata, `ConsoleSettings` (history size and file, directory created here); builders with checks in `build()` for `ls`, `inspect`, `cache`, `explain`; `cache`, `inspect` and `test` honour `[aw.paths]`; `aw new` scaffolds every kind, depends on the released `aw-sdk` (a path only through `.sdk()`), and writes its own `rust-toolchain.toml` from `TOOLCHAIN_CHANNEL`.
- `aw-cli`: clap projected from the catalogue with no value parsers, defaults, help text or version flag; clap errors mapped to `UsageError`; `run(args, env, interrupts)`; terminal failures are `AwError::Terminal`; labels and settings come from Layer 2.
- `aw`: captures the environment, owns the tokio runtime, the Ctrl-C watcher and `Interrupts`; installs no logger.
- Guest: `aw-sdk-macros` writes `setup` and `commands` and adds `models` (middleware passes on; an end with presets lists their models); `aw-sdk` `ModelInfo`, `Model::models`, SDK-owned `log::Level`, `#[non_exhaustive]` on `Output`, `ExitStatus`, `ProcessError`, `HttpError` and `sse::Event` with constructors; providers' `list_models`; `aw-model-anthropic` and `aw-model-openai` declare presets (Anthropic; OpenAI and Ollama) with endpoint variables `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `OLLAMA_HOST`; `aw-input-stdin` declares `/help` and `/quit`.
- `xtask`: `published` writes presets with digests; `sync [--write]` checks the presets, the toolchain channel and the `aw-sdk` version against the guest; `make test` runs it.

## UX
- First run and `aw init` follow `aspec/uxui/cli.md`: presets with a key first, local servers last and unprobed, a `listing` status, recommended model first, a warning and the suggested models when listing fails.
- `aw --version` / `-V`. Command-line errors name the flag, command or value and point at the right `--help`.
- New codes: AW0130 (usage) an endpoint variable holds no address, fix: set it to `host:port` or a URL; AW0131 (usage) a test case's `kind` is not exported, fix: `kind`; AW0132 (usage) `aw init --model` with a component without presets, fix: `setup(…)` or `aw add`; AW0225 (runtime) a file aw reads could not be read, split from AW0205 (write); AW0226 (runtime) the terminal could not be used, split from AW0211; AW0318 (integrity) a component given on the command line exports no hook, split from AW0310; AW0319 (integrity) a registry sent more bytes than announced, split from AW0311; AW0507 (usage) `--kind` names a kind the component does not export, split from AW0305. AW0200 has a fix.

## Security
- New rule 19 in `security.md`: setup runs a model hook only with pinned bytes, a scratch state directory and exactly the preset's grants, only when the key is set, with a deadline. Presets carry no secret references. `aw add` still offers every grant for consent; `aw-model-openai` no longer requests an `http` grant of its own.

## Edge cases
- A key variable that is unset skips listing; the manifest is still saved and the run ends with AW0123.
- An endpoint variable with a path replaces the default path; one without keeps it.
- A model component with presets but no `models()` lists its presets' models; one without presets answers `unsupported`, and setup falls back.
- `aw add` of a name the defaults or a plugin already use fails before any question.

## Tests
- Unit: preset validation and config, endpoint moves, macros, usage errors and choices, init ordering, fallback and missing keys, error codes and fixes, `aw new` templates and dependency.
- Integration (`aw-test`): the catalogue lists the fixture's, Anthropic's and an OpenAI-compatible server's models; unsupported; a preset without the grant is denied and sends nothing.
- End-to-end: snapshots for help, `--version`, usage errors and `aw add`; scaffolds for every kind; tests point provider endpoint variables at nothing so no request leaves the machine.

## Documentation
- `docs/wit.md` (models, `model-info`, `setup`, `commands`), `docs/writing-hooks.md`, `docs/chat.md`, `docs/commands.md` and `docs/errors.md` (generated), skills `aw-model-hooks`, `aw-input-hooks`, `aw-prompt-hooks`.
