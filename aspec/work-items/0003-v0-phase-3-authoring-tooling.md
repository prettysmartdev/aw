# Work Item: Feature

Title: v0 phase 3: authoring tooling
Issue: https://github.com/prettysmartdev/aw/issues/4

## Summary
- Bare `aw` with no manifest sets up an agent in two questions and starts chatting. Hook authors create, test, inspect and add hooks with `aw new`, `aw test`, `aw inspect` and `aw add`, and coding agents get one skill per hook kind.

## User stories

### User story 1
As a: user

I want to:
run `aw` for the first time, press Enter at each question and be chatting

So I can:
try aw without writing a manifest.

### User story 2
As a: hook author

I want to:
run `aw new --kind gate no-rm`, change the hook and run `aw test`

So I can:
get a working, tested hook without knowing WIT or the harness.

### User story 3
As a: user

I want to:
run `aw add hook.wasm` and be asked about each permission it requests

So I can:
add a third-party hook without reading its source to find what to grant.

## Implementation details
- `aw-sdk-macros`: `#[aw::hook(permissions(..))]` and `#[aw::tools(permissions(..))]` embed requested permissions as JSON in an `aw:metadata` custom section (`wit.md`, "Component metadata"). No WIT change.
- `aw-data` (L0): `ComponentMetadata` and `PermissionRequest` read the section; `NewHook` writes `[[hook]]` entries; manifests may leave the driver out when a harness asks.
- `aw-engine` (L1): `ComponentInfo` inspects a component without instantiating it; `StackEnds` lets a host answer a hook's calls at the ends of its stacks; `LiveHooks` calls any hook's exports directly. `Prepared` keeps each component's metadata.
- `aw-engine` (L1): `aw_engine::harness` with `Harness`, `Running`, `Transcript`, `LiveModel`; test cases (`tests/<case>.toml`) with golden files and recorded transcripts. `aw-test` re-exports it for `cargo test` and stays a dev-dependency only.
- `aw-command` (L2): `InitCommand` (and first run through `Command::FirstRun`), `AddCommand`, `LsCommand`, `NewCommand`, `TestCommand`, `InspectCommand`, `CacheCommand`, `ExplainCommand`; the `Ask` frontend trait with `Question`; help and `docs/commands.md` and `docs/errors.md` generated from `CommandCatalogue` and the error table.
- `aw-cli` (L3): pickers for questions, rendering for ls, inspect and ungranted requests; clap's help is replaced by the catalogue's.
- `skills/` and `plugin.json`: Agent Skills for every hook kind, testing and manifests, checked by `xtask skills`.

## UX
- First run and `aw init` ask for the model and whether the agent may edit files in the current directory; the provider question is skipped while only Anthropic is available.
- New codes: AW0122 manifest exists, AW0123 API key not set, AW0124 hook name taken, AW0125 invalid test case, AW0126 no model to record with, AW0127 invalid manifest name, AW0212 hook crate did not build, AW0214 golden file differs, AW0215 cargo not runnable, AW0309 invalid metadata, AW0310 no hook export, AW0405 not a hook crate, AW0406 unknown error code, AW0502 first run needs a terminal, AW0503 several kinds exported, AW0504 crate directory exists, AW0505 invalid crate name, AW0506 cannot scaffold that kind.

## Security
- Requested permissions grant nothing. `aw add` asks for each with No preselected, grants all only with `--yes`, and grants none without a terminal; `aw check` lists requests left ungranted.
- The compiled cache is created owner-only; loading it runs native code outside the sandbox.
- `unsafe` is denied in both workspaces; every exception has a scoped allow and a SAFETY comment.

## Edge cases
- A component exporting several kinds needs `--kind`; a name taken in the manifest needs `--name`.
- `aw init` without a terminal takes the defaults; first run without one fails with AW0502.
- `aw init` saves the manifest before failing for a missing key, so setting the key is the only step left.

## Tests
- unit: metadata parsing, entry writing, catalogue, help, generated docs, every error code, scaffold templates.
- component: harness golden transcripts for every phase 2 component (`crates/aw-test/tests/agent.rs`).
- end-to-end: authoring commands without a terminal, first run in a pseudo-terminal, every scaffolded kind built offline, tested and checked, a changed hook failing its golden file, and `aw test --record` against the fake Anthropic API.

## Documentation
- `docs/writing-hooks.md` (new crates, permissions, testing), `docs/manifest.md` (init, add, requested permissions), generated `docs/commands.md` and `docs/errors.md`.
