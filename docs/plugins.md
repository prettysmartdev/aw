# Plugins

aw loads [Agent Plugins](https://github.com/agentplugins/agent-plugins-spec) 1.0.0: a directory with a `plugin.json` that bundles skills and MCP servers, and that other clients load too. A plugin can also ship aw hooks of its own.

```toml
[[plugin]]
path = "./plugins/devtools"
permissions = { http = ["deploy.example.com:443"], process = ["./bin/validator"] }
```

See [`[[plugin]]`](manifest.md#plugin) for every field.

## What a plugin becomes

aw reads the plugin when it loads the manifest and adds one hook for each part it has, named `<plugin>:<part>`, between the defaults and the manifest's own hooks:

| Part | Hook | Component | Grants |
|---|---|---|---|
| `skills/*/SKILL.md` | `<plugin>:skills` | `aw-skills`, its context and tools only (no `allowed-tools` gate) | read-only: the plugin's `skills/` |
| `mcp.json` | `<plugin>:mcp` | `aw-mcp` | the entry's `permissions`; read-only: the plugin; read-write: its data directory |
| `extensions["dev.prettysmart.aw"].hooks` | `<plugin>:<name>` | the plugin's own `.wasm` | only `hooks.<name>.permissions` from the manifest |

`aw check` shows each with `(plugin <name>)`. The manifest replaces or removes a plugin's hook by its full name, as any hook below it.

- **Skills** are read as [Skills](manifest.md#skills) describes, from the plugin's `skills/` directory.
- **MCP servers** follow the plugin's `mcp.json`. A stdio server's `command` is a program name or a path in the plugin starting with `./`, and it runs in the plugin's directory unless its `cwd` says otherwise. aw sets `PLUGIN_ROOT` (the plugin directory) and `PLUGIN_DATA` (its data directory) for it, and replaces `${PLUGIN_ROOT}` and `${PLUGIN_DATA}` in its `args`, `env` values and `cwd`. A remote server uses HTTPS, or HTTP to `localhost`. Each still needs its program, host or variable in the entry's `permissions`, as any MCP server does.
- **`PLUGIN_DATA`** is `<data>/plugins/<plugin>` in the aw home (moved with `--data-dir`). aw creates it, keeps it across updates and never deletes it; `aw cache clean` leaves it alone.

## When parts are broken

A plugin's parts fail on their own, as the specification asks:

- A `plugin.json` that breaks the 1.0.0 schema rejects the plugin, and aw does not start ([AW0323](errors.md#aw0323)): you asked for it.
- An invalid `mcp.json` leaves the MCP servers out with a warning ([AW0321](errors.md#aw0321)); an invalid server entry, an `sse` server, or one that does not start is skipped by the MCP hook with a warning in the log.
- An invalid aw hook entry leaves that hook out with a warning ([AW0322](errors.md#aw0322)).
- A skill without a description is skipped; `/skills` says why.
- Unknown `plugin.json` fields and a `hooks.json` (Agent Plugins 1.1.0, a draft aw does not run) are reported and ignored ([AW0324](errors.md#aw0324)).

## Pinning

`aw.lock` pins each plugin by a digest of every file in its directory (`.git` aside; symbolic links are recorded, not followed). A plugin whose files change is refused until you pin it again with `aw update` ([AW0325](errors.md#aw0325)). The plugin's own `.wasm` hooks are covered by that digest.

## Shipping aw hooks in a plugin

List them under aw's extension namespace in `plugin.json`, as `[[hook]]` tables in JSON, with `path` relative to the plugin's `dev.prettysmart.aw/` directory:

```json
{
  "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
  "name": "devtools",
  "extensions": {
    "dev.prettysmart.aw": {
      "hooks": [
        { "name": "lint", "kind": "gate", "path": "lint.wasm", "config": { "strict": true } }
      ]
    }
  }
}
```

Other clients ignore the namespace and load the plugin's skills and MCP servers as usual. Only `path` sources inside the plugin are allowed. A hook's `config` may not read environment variables, and `permissions` and `limits` in the plugin are not applied: the user grants them in the manifest, under `hooks.<name>`. The permissions the component itself asks for are shown by `aw check` and `aw inspect`, as for any component.

## Security

A plugin never grants itself anything. Its MCP servers get only the entry's `permissions`, and its hooks only `hooks.<name>.permissions`. The one exception is access to its own files: its skills and MCP hooks may read the plugin's directory, and the MCP hook may write the plugin's data directory. Listing the plugin in the manifest is the consent to that. A stdio server runs natively with your rights, like any granted program.
