# Work Item: Feature

Title: Agent Plugins (`[[plugin]]`)
Issue: https://github.com/prettysmartdev/aw/issues/19

## Summary
- `[[plugin]]` in `aw.toml` loads an [Agent Plugin](https://github.com/agentplugins/agent-plugins-spec) (spec 1.0.0) from a directory: its `skills/` become an `aw-skills` hook, its `mcp.json` an `aw-mcp` hook and its `dev.prettysmart.aw` extension aw hooks, all named `<plugin>:<part>` in a plugin layer between the defaults and the manifest.
- The plugin grants nothing: the entry's `permissions` (`http`, `env`, `process`) and `hooks.<name>` give grants and config. Files are pinned in `aw.lock`.
- The `plugin.json` checker moves from `xtask` to `aw-data` (`aw_data::plugin`).

## User stories

### User story 1
As a: user

I want to:
add a plugin written for other agents with one `[[plugin]]` entry

So I can:
use its skills and MCP servers in aw with the grants I choose.

### User story 2
As a: hook author

I want to:
ship aw hooks inside an Agent Plugin

So I can:
distribute one directory that works in aw and in other clients.

## Implementation details
- **L0 (`aw-data`).**
  - `plugin`: `PluginManifest::check` (closed schema; unknown fields kept as ignored, non-fatal), `check_mcp`, `valid_plugin_name`, `tree_digest` (sorted path/kind/sha256, `.git` skipped, links recorded).
  - Manifest: `PluginEntry { source: Path | Named, permissions, hooks, skills, mcp }`; plugin permissions accept `http`, `env`, `process` (`./` programs resolved inside the plugin).
  - Resolution: a plugin layer per entry, in order; `skills` hook (`dirs = [<root>/skills]`, `fs` read-only), `mcp` hook (`file`, `plugin = {root, data}`, `fs` root read-only and data read-write, the entry's `http`/`env`/`process`), extension hooks (`path` inside `dev.prettysmart.aw/`, pinned by file digest, no `source`, no env-reading config, permissions and limits from the manifest only). Broken parts are left out with warnings (`ResolvedManifest::warnings`).
  - Data directory: `<aw data>/plugins/<name>`, created at resolution.
  - Lock: `[[plugin]] name, source, sha256` (tree digest); `check_plugins` verifies or sets.
  - `Defaults` carries the component set so the plugin layer uses pinned published components.
- **L1 (`aw-engine`).** `prepare` checks plugin pins; plugin hooks follow the default pin rules.
- **L2 (`aw-command`).** Codes, help, `aw explain`; warnings shown as notices by `aw check` and `aw run`; the watcher includes `plugin.json` and `mcp.json`.
- **L3 (`aw-cli`).** `aw check` marks plugin hooks `(plugin <name>)`.
- **Component `aw-mcp`.** `plugin` config: `./` commands resolved inside the root, `cwd` defaults to the root, `${PLUGIN_ROOT}`/`${PLUGIN_DATA}` expanded once in `args`, `env`, `cwd`, both set in the server's environment; remote servers HTTPS (plain HTTP to loopback only).
- **xtask.** Depends on `aw-data` for the checker (allowed in `layers`).
- No WIT change.

## UX
- `docs/03-manifests.md`: `[[plugin]]` and the plugin guide.
- New codes:
  - **AW0170** (usage): a plugin's `process` grant names a program outside the plugin.
  - **AW0171** (usage): a `[[plugin]]` entry needs exactly one of `path` or `name`.
  - **AW0172** (usage): `hooks.<name>` names a hook the plugin does not ship (lists those it does).
  - **AW0321** (integrity, warning): `mcp.json` invalid; MCP part left out.
  - **AW0322** (integrity, warning): an aw hook in the extension is invalid; left out.
  - **AW0323** (integrity): `plugin.json` invalid.
  - **AW0324** (integrity, warning): a field or file aw ignores (unknown fields, `hooks.json`).
  - **AW0325** (integrity): the plugin changed since `aw.lock`; run `aw update`.
  - **AW0408** (not found): the plugin directory does not exist.

## Security
- Rule 2/3/5 extended: a plugin is data; nothing in it grants a capability. `process` entries resolve inside the plugin; hook config may not read env; extension hooks may not name a registry `source`.
- Integrity: tree digest pinned; a changed plugin is refused under `Verify` until `aw update`.

## Edge cases
- Both or neither of `path`/`name`; missing directory; symlinked files (digest records the target); `sse` servers skipped; zero servers → no MCP hook; an extension hook named `skills`/`mcp`; `${PLUGIN_ROOTX}` not expanded; `cwd` escaping the root.

## Tests
- `aw-data`: schema, names, problem spans, mcp, tree digest, resolve layering and order, replace/remove by full name, warnings, errors, named plugins and pinning; lock round-trip.
- `aw-mcp` guest tests: `PluginDirs::prepare`.
- `xtask`: the checker through `aw-data`.
- aw-test `plugins.rs`: the specification's example plugin loads; parts join the agent with the manifest's grants (fake MCP over stdio and HTTP, a plugin hook); a changed plugin is refused until re-pinned.
- `aw-command`: the code table.

## Decisions
- Fixtures written from the spec text's examples (the spec repository ships no example directories), CC-BY-4.0 attribution in `NOTICE.md`.
- Deferred: `aw add <plugin>`, plugins in `aw inspect`, `oci://` plugins, `hooks.json`.

## Documentation
- `docs/03-manifests.md` (`[[plugin]]`, the plugin guide), `docs/07-command-reference.md`, `docs/08-error-reference.md`; `skills/aw-plugins`, `skills/aw-manifests`; aspec architecture, security, cli, foundation.
