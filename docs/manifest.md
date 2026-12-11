# Manifests

A manifest (`aw.toml`) lists the hooks of an agent: which component runs each step of the loop, what each may touch, and how they stack.

```toml
[aw]
manifest = 1

[[hook]]
name = "driver"
kind = "driver"
path = "components/driver.wasm"

[[hook]]
name = "fs"
kind = "tools"
path = "components/tools-fs.wasm"
permissions = { fs = [{ host = "{cwd}", guest = "/work", mode = "rw" }] }

[[hook]]
name = "anthropic"
kind = "model"
path = "components/model-anthropic.wasm"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }
limits = { memory_mb = 128, call_timeout_ms = 60000 }
```

Relative paths are relative to the manifest's directory.

`aw init` writes a manifest like this one into the aw home by asking which model to use and whether the agent may edit files in the current directory; `aw init --global <name>` writes `manifests/<name>.toml`, which `aw run <name>` runs and `aw ls` lists. `aw add <component.wasm>` appends a hook, pins its digest and offers the permissions the component asks for.

## `[aw]`

| Field | Meaning |
|---|---|
| `manifest` | Format version. Required; this release reads `1`. |
| `defaults` | `false` drops the release's default hooks. Default `true`. |
| `log` | `{ level, stderr, file }`: the lowest level written to the session log (default `info`), the lowest level also shown on stderr (default `warn`), and a log file replacing the default one. Levels are `trace`, `debug`, `info`, `warn`, `error`. |
| `paths` | `{ state, data, cache }`: move these directories for this manifest. See [commands.md](commands.md#files-and-locations). |

## `[[hook]]`

| Field | Meaning |
|---|---|
| `name` | Unique name: lowercase letters, digits, `-` and `_`, at most 64 characters. A hook named like a default hook replaces it in place. |
| `kind` | `driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output` or `lifecycle`. A manifest has exactly one driver. |
| `path` | The component file: a WASI 0.3 component built for `wasm32-wasip3`. |
| `sha256` | Optional digest the component must match, as 64 hex digits. |
| `stack` | The named stack the hook belongs to within its kind. Default `main`. |
| `uses` | Binds the hook's imports of other kinds to named stacks, e.g. `uses = { model = "cheap" }`. |
| `config` | Values the component reads through `wasi:config`. |
| `permissions` | What the component may touch. Nothing by default. |
| `limits` | `{ memory_mb, call_timeout_ms }`. |

### Stacks

Hooks of one kind stack in manifest order. A middleware component imports and exports its kind's interface: aw links its import to the next hook of the same stack. When a stack runs out, a built-in terminal answers:

| Kind | Terminal answer |
|---|---|
| `input` | no more input: the session ends |
| `context` | the request unchanged |
| `model`, `prompt`, `output` | `unsupported` |
| `tools` | no tools; every call is not handled |
| `gate` | deny: no gate allowed the call |
| `lifecycle` | nothing |

A hook's imports of other kinds go to the head of that kind's `main` stack, or to the stack `uses` names. For example, a context hook that summarises with a cheaper model:

```toml
[[hook]]
name = "summarise"
kind = "context"
path = "summarise.wasm"
uses = { model = "cheap" }

[[hook]]
name = "haiku"
kind = "model"
stack = "cheap"
path = "model.wasm"
```

The release's default hooks sit at the bottom of their stacks, below the manifest's own entries.

## Default hooks

Unless `[aw] defaults = false`, every manifest gets these hooks, so a manifest only needs a model and the tools it wants. [`examples/aw.toml`](../examples/aw.toml) is a complete agent.

| Name | Kind | Component | Does |
|---|---|---|---|
| `driver` | driver | `aw-driver-default` | Reads a message, asks the model, runs the tools it calls (each checked by the gate) and repeats until the model answers without tools. |
| `input` | input | `aw-input-stdin` | Reads messages at the `›` prompt. |
| `context` | context | `aw-context-basic` | Adds the system prompt. |
| `gate` | gate | `aw-gate-ask` | Asks before each tool call. |
| `output` | output | `aw-output-cli` | Renders the chat: streamed Markdown, the thinking spinner and tool lines. |
| `prompt` | prompt | `aw-output-cli` | Asks questions with a single keypress. |

A hook with the same name replaces a default in place, with its own config. In this release the defaults are the components `make guest` builds in `target/wasm32-wasip3/release`; like any hook they are pinned in the lock file, so run `aw update` after rebuilding them.

### Settings of aw's components

| Component | `config` | Default |
|---|---|---|
| `aw-driver-default` | `max_steps`: model calls in one turn before it stops | `100` |
| `aw-context-basic` | `system`: the system prompt; `max_tokens`: a cap on each answer | a short assistant prompt; none |
| `aw-gate-ask` | `allow`: tool names allowed without asking, e.g. `["read_file", "list_dir"]` | `[]` |
| `aw-output-cli` | `show_thinking`: stream the model's thinking dim instead of `thought for 6s` | `false` |
| `aw-model-anthropic` | `model`, `api_key` (required); `max_tokens`; `effort` (`low` … `max`); `base_url` | `64000`; the model's default; `https://api.anthropic.com` |
| `aw-model-retry` | `attempts`; `delay_ms`, doubled after each retry. Stack it above a model. | `3`; `1000` |
| `aw-tools-fs` | `root`: the guest directory paths are relative to. Tools: `read_file`, `write_file`, `list_dir`, `edit_file`. | the first directory granted |

aw also ships components that are not defaults; add them as hooks. [`examples/`](../examples) has a manifest for each.

| Component | `config` | Default |
|---|---|---|
| `aw-model-openai` | `model` (required); `api_key`; `base_url`, ending in `/v1`; `max_tokens`; `reasoning_effort` (`minimal` … `high`). Speaks the Chat Completions API of OpenAI and of compatible servers such as Ollama, vLLM and LM Studio. | no key; `https://api.openai.com/v1`; the server's limit; the model's default |
| `aw-tools-shell` | `shell`: the program and arguments a command line follows; `cwd`. Tool: `shell`. Needs `process = ["sh"]`. | `["sh", "-c"]`; the first directory granted |
| `aw-mcp` | `mcpServers`: servers in the `mcp.json` format; `file`: an `mcp.json` in a granted directory; `timeout_ms` per request. Tools are named `<server>__<tool>`. | none; none; `60000` |
| `aw-context-compact` | `threshold`: estimated tokens (4 characters each) above which older turns are summarised; `keep_turns`: the latest user turns always sent as they are. Summarises with the model stack it `uses`. | `100000`; `2` |

#### Ollama

`aw-model-openai` reaches Ollama at `base_url = "http://localhost:11434/v1"` with `permissions = { http = ["localhost:11434"] }` and no key. Ollama differs from OpenAI in ways to know:

- It cuts requests longer than its context length, a few thousand tokens by default, without an error. Start it with a larger `OLLAMA_CONTEXT_LENGTH` and add `aw-context-compact` with a `threshold` below it.
- A model that is not pulled fails with the `ollama pull` command to run; a server that is not running fails with `ollama serve`.
- Only models trained for tool calls (such as Qwen 3 and Llama 3.1) can use tools.

#### MCP servers

`aw-mcp` reads server entries in the Agent Plugins `mcp.json` format: `{ type = "stdio", command, args, env, cwd }` or `{ type = "streamable-http", url, headers }`. Values may be secrets, such as `headers = { Authorization = { env = "MCP_TOKEN" } }`. A stdio server's `command` must be granted in `permissions.process` and an HTTP server's host in `permissions.http`. An entry with an unknown field or type, or a server that does not start, is skipped with a warning and the others work.

### `config`

Each key becomes one `wasi:config` value. Strings are passed as they are; other values (numbers, booleans, arrays, tables) are passed as JSON. A value written `{ env = "NAME" }`, at any depth, is replaced by the environment variable `NAME` when aw starts. The hook fails to load if it is unset. Secrets are passed only to the hook whose config names them, never to its environment, the lock file or error messages.

### `permissions`

| Grant | Form | Allows |
|---|---|---|
| `fs` | `[{ host = "<dir>", guest = "/path", mode = "ro" }]` | the host directory, mounted at the absolute guest path; `mode` is `ro` (default) or `rw`. `{cwd}` in `host` is the directory aw was started in. |
| `http` | `["host:port"]` | outgoing HTTP requests to exactly that host and port. Each request, including a redirect, is checked. |
| `env` | `["NAME"]` | the named environment variables, also for the programs the hook starts. |
| `process` | `["git", "/usr/bin/env"]` | starting exactly these programs: a name found on aw's `PATH`, or an absolute path. Arguments are passed as they are, with no shell. A program sees only the `env` grant's variables and those the hook sets, runs in a granted directory or where aw started, and is killed when waiting for it takes longer than `call_timeout_ms` or the hook ends. |

Components built with `aw-sdk` can say which permissions they need. That grants nothing: `aw check` shows each request the manifest leaves ungranted, `aw inspect` lists them and `aw add` asks before granting each one (`--yes` grants them all).

A request to a host that is not granted fails inside the component and aw shows [AW0213](errors.md#aw0213); the session continues. Starting a program that is not granted fails the same way with [AW0216](errors.md#aw0216): `git` grants `git` only, not `/usr/bin/git`, `./git` or `sh -c git`. Without an `fs` grant a component sees no files, and without an `env` grant no variables.

A granted program runs natively, outside the sandbox, with your rights: grant only programs you would run yourself, and keep a gate in front of tools that start them.

### `limits`

| Limit | Default | Range |
|---|---|---|
| `memory_mb` | 256 | 1–4096 |
| `call_timeout_ms` | 30000 | 1–3600000 |

`memory_mb` caps the component's total linear memory. `call_timeout_ms` caps the time the component itself computes during one call; time spent waiting on other hooks, the network or the user does not count. A hook that breaks a limit fails that call ([AW0202](errors.md#aw0202), [AW0203](errors.md#aw0203)) and the next call gets a fresh instance; the session continues unless the hook was the driver. It also bounds waiting for a program the hook started, which is then killed.

## The lock file

The lock file sits beside its manifest: `aw.toml` keeps `aw.lock`, `manifests/work.toml` keeps `manifests/work.lock`. It records the SHA-256 of each hook's component the first time it loads. On every later load the component must match ([AW0301](errors.md#aw0301)); run `aw update` after changing a component on purpose. Commit the lock file with the manifest.
