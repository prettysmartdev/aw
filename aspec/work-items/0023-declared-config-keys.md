# Work Item: Feature

Title: Config keys in component metadata, told to the model and checked before a hook starts
Issue: none (found in a chat log)

## Summary
- Every component built with `aw-sdk` declares the config keys it reads. aw checks a hook's `config` against them at start, at a reload and before a manifest edit is written, and refuses a mismatch with AW0146 and the key written correctly. `manifest_available` and `aw inspect` list the keys.
- In the log that prompted this, the model wrote `config = { program = "cargo" }` (a string, not a list). aw accepted the edit, and the hook failed on the next turn with "config: `program` must be a sequence". The model had never been told any component's config keys, and nothing checked config before the hook ran.

## User stories

### User story 1
As a: user

I want to:
ask the agent to add or change a hook

So I can:
have a mistaken config refused with a fix the model can act on, not written and then break the next message

### User story 2
As a: user

I want to:
see what config a component reads, with types and defaults, and have a typo in my manifest named at start

So I can:
write config right the first time, without reading the component's source

### User story 3
As a: hook author

I want to:
declare my config keys by deriving `aw::Config` on the struct I already deserialize

So I can:
have aw check and explain my config without writing a schema by hand

## Implementation details
- `aw-sdk-macros` (guest): `#[derive(aw::Config)]` (`src/config.rs`) writes `{"aw":1,"config":[{key, doc, type, default?, default_doc?, required?, secret?, hidden?}]}` into `aw:metadata`. It infers the type from the Rust type and `required` from serde. `#[config(default, default_doc, one_of, json, hidden, doc, key)]` say what it cannot infer. A `#[serde(default = "f")]` default must be stated, and the derive generates a unit test that checks it equals `f()`. Re-exported from `aw-sdk`.
- Every component in `guest/components/*` derives it. `aw-mcp`'s `plugin` is `hidden`, because aw sets it.
- L0 `aw-data`: `config_keys.rs` has `ConfigKeyDecl`, `ConfigType`, `ConfigProblem`, `parse_config` and `check_config`. `ComponentMetadata.config` is `None` when a component declares no keys, and its config is then unchecked. `ResolvedConfig` records each value's `Shape`, so `"cargo"` and `["cargo"]` differ. `WrittenAt.config` locates errors. `Settings::build` runs `check_config` first, so start, reloads and `aw:host/manifest` apply all go through it. `AvailableComponent.config` is read from the published table.
- Order of checks for a manifest edit: approval comes before any fetch from a new location (security rule), and a new component's metadata is only read after it is fetched. So `Components::declared_config` returns the keys and settings the published table carries for aw's own components (at this release's version or series, or a dev build's local file), and `aw-command`'s edit path checks those before it classifies the edit or asks for approval. Any other component is checked after it is fetched and before anything is written. The log's flow, where the user approved a broken edit and then hit the error, can no longer happen for aw's components.
- L1 `aw-engine`: `aw:host/manifest` maps the keys into `component-info.config`.
- L2 `aw-command`: `ManifestError::InvalidConfig` renders as AW0146. `aw inspect` reports `config` (`InspectedConfigKey`, without hidden keys) and L3 `aw-cli` shows it under `config`.
- `aw-tools-manifest` (component): `manifest_available` lists each component's keys, or `config: none`. The descriptions of `manifest_add_hook` and `manifest_set_config` point at it.
- `xtask`: the published table carries `"config"`, and `info()` refuses a default component that declares none.
- WIT: `aw:host/manifest` `component-info` gains `config: list<config-key-info>` (key, doc, takes, default, required, secret). `aw:host@0.1.0` has never been released, so it changes in place (`wit.md` rule 2). `aw:metadata` gains `config` within version 1: a host that does not know it ignores it, and its absence means "not checked", so old components keep loading.

## UX
- New code AW0146, usage class. "hook `cargo`'s config `program` must be a list of strings, not a string", "hook `x` has no config key `progam`", "hook `x`'s config `who` must be one of \"deny\", \"client\"" or "hook `x` needs config `api_key`". It points at the hook's `config` line. The fix gives an example, written as TOML (`write it as `program = ["…"]``), then the key's doc. For an unknown key it lists the keys the component reads.
- Through `aw-tools-manifest`, the edit is refused: the user sees the error, the model gets it and its fix as the tool result, and nothing is written.
- AW0320 now covers invalid config key declarations too.

## Security
- Checking config narrows nothing and widens nothing: it refuses configs the component would fail on anyway, and before anything starts. The model learns key names, types, defaults and docs, never values. Secret keys are shown only as `{ env = "NAME" }`.

## Edge cases
- A required key that is also a setting may be left out, since a flag can supply it.
- A value set from a setting (`Shape::Set`) has been checked against the setting's type already, so it passes.
- `json` keys are only checked to be present when required. Their shape is the component's to check.
- An empty default (`[]`, `""`, `{}`) shows nothing of the key's shape, so the fix's example falls back to one made from the type.
- Third-party components built with an older `aw-sdk`, or without the derive, declare no keys and are not checked.

## Tests
- Unit (`aw-sdk-macros`): declarations from types and marks, compile errors, the generated default checks.
- Unit (`aw-data`): `declared_config` (this release only, published and local). Parsing declarations and their errors (`config_keys.rs`). Checking config: accepted configs, each wrong type, outside `one_of`, unknown keys (hidden ones not listed), missing required keys and the setting exception (`settings.rs`).
- Unit (`aw-tools-manifest`): `manifest_available` output with keys and with none.
- End to end (`crates/aw/tests`): `aw run` with `program = "cargo"` is refused with AW0146 (`cli__invalid_config`). In a chat, `manifest_add_hook` with `program = "cargo"` and `manifest_set_config` with an unknown key are refused before any approval prompt and before writing, and the next turn runs (`pty.rs`). `aw inspect` shows the keys (`authoring__inspect`).

## Documentation
- `docs/03-manifests.md` (`config`, Edits from the agent), `docs/05-writing-hooks.md` (`#[derive(aw::Config)]`), `docs/06-wit-interfaces.md` (metadata `config`, `component-info.config`), `docs/08-error-reference.md` (generated).
- `aspec/architecture/wit.md` (Component metadata), `aspec/uxui/cli.md` (manifest edits).
- Skills: the config bullet of every `aw-*-hooks` skill, `aw-tools-hooks` (`available`), `aw-manifests`.
