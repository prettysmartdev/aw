---
name: aw-manifests
description: "Writes and changes aw manifests (aw.toml and named manifests in the aw home): which components run each hook kind, how hooks stack, their config, secrets, permissions and limits, and the lock file. Use when creating or editing an aw agent's manifest, adding a hook to it, granting a component a permission, or fixing an aw manifest error."
---

# aw manifests

A manifest lists the hooks of an agent. aw selects one in this order: `-m <path>`, `aw run <name>` (`manifests/<name>.toml` in the aw home), `$AW_MANIFEST`, `./aw.toml`, then `manifests/default.toml`. A `./aw.toml` or `$AW_MANIFEST` path the user has not approved is shown and asked about at the terminal before anything runs (`Trust this manifest? [y/N]`), and again when it later widens; without a terminal it is AW0152, so run `aw` once in a terminal or pass `-m`.

```toml
[aw]
manifest = 1

[[hook]]
name = "anthropic"
kind = "model"
source = "aw:model-anthropic@0.2"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }

[[hook]]
name = "fs"
source = "aw:tools-fs@0.2"
permissions = { fs = [{ host = "{cwd}", mode = "rw" }] }
```

`source` names a component in a registry (`aw:<name>@<version>` for aw's own, `oci://<registry>/<repository>:<tag>` for any other); `path` names a local file, relative to the manifest. A hook joins every kind its component exports, as one instance; `kind` is optional and narrows it to a kind or a list of kinds. Unless `[aw] defaults = false`, the release's default hooks (`driver`, `input`, `context`, `gate`, and `ui` for the terminal's output and prompt) sit at the bottom of their stacks, so a working agent needs only a model hook.

## Commands

| Task | Command |
|---|---|
| Create an agent interactively | `aw init`, or `aw init --global <name>` |
| List named manifests | `aw ls` |
| Add a component as a hook | `aw add <file.wasm or source> [--to <name>] [--name <hook>] [--kind <kind>] [-y]` |
| See what a component exports and asks for | `aw inspect <file.wasm or source>` |
| Validate without running | `aw check` (`--json` for tools) |
| Pin rebuilt components or moved tags | `aw update` |
| Approve a project manifest (`./aw.toml`, `$AW_MANIFEST`) without running it | `aw trust` (`--yes` without a terminal, `--forget` to be asked again) |
| Explain an error code | `aw explain AW0213` |

Prefer `aw add` over writing an entry by hand: it pins the digest in the lock file and offers the permissions the component requests.

## Rules

- Grant the least that works. Every capability comes only from `permissions`; a component's own requests grant nothing. `aw check` lists requests that are not granted.
- When `aw check` warns that a hook asks to stand first in a stack, do what the warning says, usually moving its `[[hook]]` entry above the ones it names: below them it misses calls.
- Never write a secret into a manifest: use a reference, `{ env = "NAME" }`, in `config`, with `format` when the value needs fixed text around it: `Authorization = { env = "GH_TOKEN", format = "Bearer {}" }` (exactly one `{}`, `{{`/`}}` for literal braces, no line breaks, at most 256 bytes, else AW0151). A reference has only `env` and `format`: any other key (`prefix`, `Env`) is AW0149, never plain text. It is accepted only where the component takes a secret (`aw inspect` shows `secret` or `secrets at headers.*.*`); anywhere else is AW0150.
- `fs` grants mount a host directory; `{cwd}` is the directory aw runs in `{home}` the user's home directory, and `{add-dir}` every directory the user gives a run with `--add-dir` (no other `{…}` placeholder exists: AW0160). `{add-dir}` is the whole `host`, without `guest`, at most once per hook (AW0110); add it with the mode that fits to a hook that should work in those directories, such as the file tools. Without the flag it gives nothing, and adding it is a widening change. Leave out `guest` so the hook sees the directory at its host path, the one the shell uses; set `guest = "/path"` only when the hook needs a fixed path. Use `mode = "ro"` unless the hook must write. Symbolic links out of a granted directory are refused: grant their target too.
- `http` grants are `host:port`, or a pattern: `*.example.com:443` (subdomains only), `*:443` (any public host), `example.com:*` (any port); never `*:*`, and `*` only as a whole label. A pattern never reaches an IP address, `localhost` or a private address; grant those by name, as `localhost:11434`.
- `https` is the only scheme a hook has by default; plain HTTP needs `schemes = ["http"]` beside the `http` grant (Ollama: `http = ["localhost:11434"], schemes = ["http"]`).
- `[[plugin]]` loads an Agent Plugin (`path` or `name`); its parts become hooks `<plugin>:skills`, `<plugin>:mcp` and `<plugin>:<hook>`, with only the grants the entry gives (`permissions` for MCP servers, `hooks.<name>.permissions` for its own hooks). See the `aw-plugins` skill.
- `conversation = "write"` lets a hook other than the driver rewrite what the model is told; grant it only to hooks that need it, such as `aw-context-compact`.
- `./aw.toml` and a path in `$AW_MANIFEST` are approved by the user before anything of them is fetched or run (`aw`, `aw update` and `aw trust` ask; without a terminal AW0152, so CI runs `aw trust --yes` first or names the manifest with `-m`). `aw check` reads an unapproved one offline. A widening change asks again, and so does a change to the `file` of MCP servers a hook with a `process` grant names. Never approve for the user.
- After changing a component, run `aw update`; a digest that differs from the lock file is an error, never a warning.
- A private registry needs `AW_REGISTRY_AUTH=<registry>=<token>` in the environment, never a token in the manifest.
- `status = N` lets a hook keep N status lines on screen (at most 8); grant only what the component requests.
- `terminal = true` lets a hook read the user's lines and keys and write to the terminal. The default `input` and `ui` hooks have it; a hook that replaces one with `replace = true` gets only its own grants, so give it `terminal = true` when it reads input or shows output.
- `stdio = true` lets a hook read stdin and write stdout, line by line, when aw runs with `aw -s` to serve another program. An agent for `aw -s` drops the terminal hooks and adds the protocol hook: `[aw] remove = ["input", "ui"]` and `[[hook]] name = "openresponses"`, `source = "aw:openresponses@0.2"`, `permissions = { stdio = true, conversation = "write" }` (Open Responses; `config = { approvals = "client" }` lets the client answer gate questions, else they are declined).
- `suggest = true` lets a hook suggest the user's next message, shown dim in the input line for the user to take with Tab; it is separate from `terminal`. `manifest = true` lets a hook such as `aw-tools-manifest` change the manifest (asking the user before anything widens); `aw init` adds that hook only when the user says yes.
- Hook names are lowercase letters, digits, `-` and `_`, unique in the manifest; `:` is reserved for plugin hooks (`<plugin>:<hook>`). To replace a default hook, use its name with `replace = true` (it keeps its place in the stack); to drop one, `[aw] remove = ["gate"]`. Reusing a lower layer's name without `replace` is an error (AW0118).
- `[aw] forked_from` is written by `aw --fork`, which keeps a session's manifest edits in a new named manifest; it is information only, so never add or change it.
- `[aw] requires = ">=0.2"` says which aw the manifest needs, so an older aw says to update instead of failing on unknown fields.
- `config` must match the keys the component reads; `aw inspect <component>` lists them under `config`, with what each takes and its default. A key it does not read, a value of the wrong type (`program = "cargo"` where a list of strings is taken: write `program = ["cargo"]`) or a missing required key is AW0146, at start, at a reload and before a manifest edit is written; the fix shows the key written right. aw checks inside tables and lists too: a key a fixed table does not take is AW0147 and a wrong nested value or missing nested key AW0148, each named by its path (`prices.claude-opus-5-5.input`, `headers."api.github.com".Authorization`, `fields[1]`). A table of names (`headers`, `prices`, `context_windows`) takes any names as keys; a table of fixed keys (each price: `input`, `output`, `cache-read`, `cache-write`) takes only those.
- Settings are config keys a component declares (`aw inspect` lists them): each may have a flag (`--model`) and a chat command (`/model`), and `/set <hook>.<key> <value>` changes any that may change at run time. Value order, lowest first: the component's default, `config`, a flag, a change in the chat. `settings.<key> = { flag = false, runtime = false, command = "e" }` on a hook hides or renames them or locks the setting; a manifest can never unlock one (AW0137).
- Two hooks claiming one flag or command name is AW0134, reported by `aw check`; settle it with `[aw.aliases]`: `model = "llm.model"` for a setting, `dream = "tone:dream"` for a hook's command. Names aw uses itself (`--manifest`, `/set`, `/reload`, …) cannot be taken (AW0136).
- A change to the manifest or its lock, `/reload`, `SIGHUP` or a hook edit queues a reload. All changes in the batch must affect only model, context, tools or gate hooks, leave `[aw]` settings alone and require no restart to apply at a step boundary. Otherwise the whole batch waits for the turn boundary. Changes to the driver, `[aw.paths]` or `[aw.log]` require a restart (AW0231). The default driver calls `aw::turn::step()` between tool steps with `reload = "next-step"`. Set `config = { reload = "next-turn" }` on the default driver to reload only at turn boundaries, or use `/set driver.reload next-turn` for the session, effective from the next turn.
- Widening still requires the user's answer to aw's `Apply? [y/N]` prompt, including at a step boundary. A new grant, a secret reference at a new path or reading a new variable, a higher limit, registry or outside directory, new code for a hook with grants, a new repository of a known registry, changes to driver, input, prompt or output hooks, adding, removing, reordering or reconfiguring a gate, and any config change on a hook with a `process` grant can widen. Without a chat aw refuses widening (AW0230).
- `permissions = { manifest = true }` lets a hook (such as `aw:tools-manifest@0.2`) edit the manifest through aw. It is a widening grant and never a default: grant it only to a tools hook the user wants the model to change the agent with. Its edits are classified and approved like a reload, cannot touch its own entry or any entry holding `manifest` (AW0234), and are refused over a file changed on disk (AW0235); backups live in the state directory's `manifest-history/`, and `/manifest undo` restores the last one. With `aw::manifest`, use `summary.applies` to report timing to the model. `NextStep` means the change takes effect when the current driver allows, or next turn. `NextTurn` means it waits for the next turn. `Restart` means aw must restart to load it.

See [references/fields.md](references/fields.md) for every field, stacks and `uses`.
