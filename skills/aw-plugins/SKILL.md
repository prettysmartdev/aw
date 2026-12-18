---
name: aw-plugins
description: "Packages aw hooks, skills and MCP servers as an Agent Plugin (plugin.json, skills/, mcp.json and the dev.prettysmart.aw extension) and loads plugins with `[[plugin]]` in aw.toml. Use when shipping an aw component inside a plugin, or when adding a plugin to an aw agent."
---

# Agent Plugins with aw

An Agent Plugin (spec 1.0.0) is a directory other clients load too. aw reads:

```text
devtools/
├── plugin.json            # required, closed schema
├── skills/<name>/SKILL.md # Agent Skills
├── mcp.json               # MCP servers
└── dev.prettysmart.aw/    # aw's own hooks (.wasm files)
```

## plugin.json

```json
{
  "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
  "name": "devtools",
  "version": "0.1.0",
  "extensions": {
    "dev.prettysmart.aw": {
      "hooks": [
        { "name": "lint", "kind": "gate", "path": "lint.wasm", "config": { "strict": true } }
      ]
    }
  }
}
```

- Only `$schema`, `name`, `version`, `description`, `author`, `homepage`, `repository`, `license`, `keywords` and `extensions` exist. `name` is lowercase letters, digits, `-` and `.`. A bad `plugin.json` stops aw (AW0323); check it by loading the plugin with `aw check`.
- Each aw hook is a `[[hook]]` table in JSON. `path` is relative to `dev.prettysmart.aw/` and must stay in the plugin; registry `source`s are refused. Its hooks are named `<plugin>:<name>` (`devtools:lint`); `skills` and `mcp` are taken by the plugin's own parts.
- Never put `{ "env": … }` in a hook's `config`, nor rely on `permissions`, `limits`, `stack` or `uses` there: aw ignores them (AW0322 for env), and a plugin's hook joins and calls the main stacks. A shipped hook loads only when the user's manifest names it under `hooks.<name>` (`hooks.lint = {}` is enough); tell users to add that line. The user grants in the manifest. Declare what the component needs with `#[aw::hook(permissions(...))]`, so `aw check` shows what is missing.

## mcp.json

```json
{
  "$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json",
  "mcpServers": {
    "validator": { "type": "stdio", "command": "./bin/validator", "args": ["--data", "${PLUGIN_DATA}"] },
    "api": { "type": "streamable-http", "url": "https://deploy.example.com/mcp" }
  }
}
```

- `command` is a program name or `./path` in the plugin. The server runs in the plugin directory with `PLUGIN_ROOT` and `PLUGIN_DATA` set; `${PLUGIN_ROOT}` and `${PLUGIN_DATA}` expand in `args`, `env` and `cwd` only. Never set either variable in `env`.
- Remote servers use HTTPS. aw skips `sse`.

## Loading a plugin

```toml
[[plugin]]
path = "./plugins/devtools"   # or name = "devtools" for <aw config>/plugins/devtools
permissions = { process = ["./bin/validator"], http = ["deploy.example.com:443"] }
hooks.lint = { permissions = { fs = [{ host = "{cwd}", mode = "ro" }] } }
```

- `permissions` are for the MCP servers: `http`, `env`, `process` only. `hooks.<name>` loads, grants and configures a shipped hook; one not named there is left out with a warning.
- `skills = false` or `mcp = false` leaves a part out. Replace or remove a part by its full name: `[aw] remove = ["devtools:mcp"]`.
- `aw.lock` pins the plugin's files and, on Unix, which of them are executable. After changing the plugin, or the executable bit of a file in it, run `aw update` (else AW0325).

## Test

Write the plugin under `crates/aw-test/fixtures/plugins/` or a temporary directory and resolve a manifest with `[[plugin]]` (see `crates/aw-test/tests/plugins.rs`): check the hooks `<plugin>:…`, their grants, and `warnings()` for the parts left out. Test the hook itself as any component, with `aw test` case files (the `aw-hook-testing` skill).
