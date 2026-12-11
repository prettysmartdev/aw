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

### `config`

Each key becomes one `wasi:config` value. Strings are passed as they are; other values (numbers, booleans, arrays, tables) are passed as JSON. A value written `{ env = "NAME" }`, at any depth, is replaced by the environment variable `NAME` when aw starts. The hook fails to load if it is unset. Secrets are passed only to the hook whose config names them, never to its environment, the lock file or error messages.

### `permissions`

| Grant | Form | Allows |
|---|---|---|
| `fs` | `[{ host = "<dir>", guest = "/path", mode = "ro" }]` | the host directory, mounted at the absolute guest path; `mode` is `ro` (default) or `rw`. `{cwd}` in `host` is the directory aw was started in. |
| `http` | `["host:port"]` | outgoing HTTP requests to exactly that host and port. Each request, including a redirect, is checked. |
| `env` | `["NAME"]` | the named environment variables. |

Components built with `aw-sdk` can say which permissions they need. That grants nothing: `aw check` shows each request the manifest leaves ungranted, `aw inspect` lists them and `aw add` asks before granting each one (`--yes` grants them all).

A request to a host that is not granted fails inside the component and aw shows [AW0213](errors.md#aw0213); the session continues. Without an `fs` grant a component sees no files, and without an `env` grant no variables.

### `limits`

| Limit | Default | Range |
|---|---|---|
| `memory_mb` | 256 | 1–4096 |
| `call_timeout_ms` | 30000 | 1–3600000 |

`memory_mb` caps the component's total linear memory. `call_timeout_ms` caps the time the component itself computes during one call; time spent waiting on other hooks, the network or the user does not count. A hook that breaks a limit fails that call ([AW0202](errors.md#aw0202), [AW0203](errors.md#aw0203)) and the next call gets a fresh instance; the session continues unless the hook was the driver.

## The lock file

The lock file sits beside its manifest: `aw.toml` keeps `aw.lock`, `manifests/work.toml` keeps `manifests/work.lock`. It records the SHA-256 of each hook's component the first time it loads. On every later load the component must match ([AW0301](errors.md#aw0301)); run `aw update` after changing a component on purpose. Commit the lock file with the manifest.
