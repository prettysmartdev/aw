# Manifest fields

## `[aw]`

| Field | Meaning |
|---|---|
| `manifest` | Format version; `1`. Required. |
| `requires` | Optional semver requirement on aw's version, e.g. `">=0.2"`. An older aw stops with AW0117 before reporting unknown fields. |
| `defaults` | `false` drops the release's default hooks. Default `true`. |
| `remove` | Names of hooks from lower layers (today the defaults) to drop, e.g. `["gate"]`. A name no lower layer has is AW0119. |
| `log` | `{ level, stderr, file }`: session log level (default `info`), the level also shown on stderr (default `warn`), a log file. |
| `paths` | `{ state, data }`: move these directories for this manifest. `cache` is refused: only `--cache-dir` or `AW_CACHE_DIR` moves the cache. |
| `aliases` | `[aw.aliases]`: `name = "hook.key"` gives a setting's flag and command `name`; `name = "hook:command"` gives a hook's command `/name`. Resolves collisions (AW0134). |

## `[[hook]]`

| Field | Meaning |
|---|---|
| `name` | Unique name. `:` is reserved for plugin hooks, named `<plugin>:<hook>`. |
| `replace` | `true` replaces the hook of the same name from a lower layer, in its place. A lower layer's name without it is AW0118; `replace` with no such hook is AW0119. |
| `kind` | Optional: the hook joins every kind its component exports (`driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`) as one instance. A kind, or a list such as `["output", "prompt"]`, narrows it to those. |
| `source` | A registry component: `aw:<name>@<version>`, `oci://<registry>/<repository>:<tag>` or `…@sha256:<digest>`. |
| `path` | Instead of `source`, a component file. |
| `sha256` | A digest the component must match, as well as its pin in the lock file. After changing it, run `aw update` to pin the component again. |
| `stack` | A named stack within the kind; default `main`. Drivers have no stacks. |
| `uses` | Named stacks this hook's calls of other kinds go to: `uses = { model = "cheap" }`. |
| `config` | Values passed to the component through `wasi:config`, checked at every depth against the keys the component declares (`aw inspect`). `{ env = "NAME" }`, or `{ env = "NAME", format = "Bearer {}" }`, reads a variable when aw starts, only where the component takes a secret. |
| `settings` | `settings.<key> = { flag, runtime, command }` for a setting the component declares: `flag`/`command` `false` hides, `true` keeps, a string renames; `runtime = false` locks it for the session. An undeclared key is AW0133. |
| `permissions` | `fs = [{ host, guest, mode }]` (`guest` optional: left out, the hook sees the directory at its host path, symbolic links resolved), `http = ["host:port"]`, `env = ["NAME"]`, `process = ["program"]` (exact names or absolute paths the hook may start, outside the sandbox), `conversation = "write"` (append to and replace the conversation, which every hook reads and only the driver writes otherwise), `status = N` (1 to 8 status lines kept on screen under the input; more than granted is refused whole, AW0222), `terminal = true` (read the user's lines and keys and write to the terminal; the default `input` and `ui` hooks have it, AW0223 without it). |
| `limits` | `{ memory_mb, call_timeout_ms }`; defaults 256 MB and 30 s. |

## Stacks

Hooks of one kind stack in manifest order, above the default hooks. A middleware passes calls to the next hook of its stack. When a stack runs out, a built-in terminal answers:

| Kind | Terminal answer |
|---|---|
| `input` | no more input: the session ends |
| `context` | the request unchanged |
| `model`, `prompt` | `unsupported` (also for `models()`) |
| `output` | nothing is shown |
| `tools` | no tools; a call fails with `invalid-input` |
| `gate` | deny |

A session has exactly one driver. The default hooks are `driver`, `input`, `context`, `gate` and `ui`, the terminal's output and prompt hooks in one component; an entry with one of those names and `replace = true` replaces it in place, and `[aw] remove = ["gate"]` drops one.

## The lock file

`aw.toml` keeps its pins in `aw.lock`, `manifests/work.toml` in `manifests/work.lock`. `aw run` pins new hooks; `aw add` pins the hook it adds; `aw update` re-pins every hook after a rebuild and moves registry tags to what they name now. The default hooks are pinned by the aw release instead. Commit the lock file with the manifest.
