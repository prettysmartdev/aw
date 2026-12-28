# Manifests

A manifest (`aw.toml`) lists the hooks of an agent: which component runs each step of the loop, what each may touch, and how they stack.

```toml
[aw]
manifest = 1

[[hook]]
name = "fs"
kind = "tools"
source = "aw:tools-fs@0.3"
permissions = { fs = [{ host = "{cwd}", mode = "rw" }] }

[[hook]]
name = "anthropic"
kind = "model"
source = "aw:model-anthropic@0.3"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }
limits = { memory_mb = 128, call_timeout_ms = 60000 }

[[hook]]
name = "no-rm"
kind = "gate"
path = "hooks/no_rm.wasm"
```

The release's default hooks (below) supply the driver, input, context, gate, prompt and output.

`aw init` writes a manifest like this one into the aw home by asking which model to use and whether the agent may edit files in the current directory, and in any you name with `--add-dir`; `aw init --global <name>` writes `manifests/<name>.toml`, which `aw run <name>` runs and `aw ls` lists. `aw add <component>` appends a hook for a file or a registry source, pins its digest and offers the permissions the component asks for.

### Manifests you didn't choose

With no `-m` or `aw run <name>`, aw uses `./aw.toml` from the directory it starts in ([Which manifest](07-command-reference.md#which-manifest) gives the full order). That file may have come with a cloned repository, and it decides which hooks run and what they may do. So the first time aw meets a `./aw.toml`, or a path in `$AW_MANIFEST`, it shows what the manifest adds to the defaults and asks `Trust this manifest? [y/N]` before it fetches, writes or runs anything. It asks again only when a change to the file, its lock or its plugins widens what the agent can do. Without a terminal to ask, aw stops with [AW0152](08-error-reference.md#aw0152); run `aw` or [`aw trust`](07-command-reference.md#aw-trust) once in a terminal to approve the manifest, or name it with `-m`. `aw trust` shows what a manifest allows and approves it without running it, and `aw trust --forget` makes aw ask again. A manifest named with `-m` or `aw run <name>`, and the default manifest, are never asked about, except a [fork](#forks) of a manifest that was.

## `[aw]`

| Field | Meaning |
|---|---|
| `manifest` | Format version. Required; this release reads `1`. A version aw does not know is an error saying to update aw ([AW0103](08-error-reference.md#aw0103)). |
| `requires` | Optional. The aw versions the manifest needs, as a semver requirement such as `">=0.2"`. An older aw stops with [AW0117](08-error-reference.md#aw0117) before it reports any field it does not know. |
| `forked_from` | Written by [`aw --fork`](#forks): the absolute path of the manifest this one was made from. Information only: `aw ls` shows it, and it selects and grants nothing. |
| `defaults` | `false` drops the release's default hooks. Default `true`. |
| `remove` | Names of hooks from the layers below to drop, such as `remove = ["gate"]` to run without the default gate. See [Layers](#layers). |
| `log` | `{ level, stderr, file }`: the lowest level written to the session log (default `info`), the lowest level also shown on stderr (default `warn`), and a log file replacing the default one. Levels are `trace`, `debug`, `info`, `warn`, `error`. |
| `paths` | `{ state, data }`: move these directories for this manifest. The cache is not a manifest's to move, because aw runs the compiled code in it natively: use `--cache-dir` or `AW_CACHE_DIR`. A path may not hold control or invisible characters. See [Files and locations](07-command-reference.md#files-and-locations). |
| `aliases` | `[aw.aliases]`: which hook owns a flag or command name that several claim. See [`settings` and flags](#settings-and-flags). |
| `terminal` | `[aw.terminal]`: progress, title and program status sent to the terminal. See [`[aw.terminal]`](#awterminal). |

### `[aw.terminal]`

What aw tells the terminal during a chat (see [Chatting with an agent](02-chatting.md#your-terminals-tab-and-title)).

| Field | Meaning |
|---|---|
| `osc` | `"auto"` (default): progress and titles in terminals aw recognises from their environment variables. `"on"`: also in others, progress only. `"off"`: never, and no program status either. |
| `title` | The window title while aw runs. Default `"aw · {state}"`. `{state}` is `working`, `needs you`, `error`, or empty when idle (a separator such as ` · ` next to it goes too); `{manifest}` is the manifest's name. `""` leaves the title alone. |
| `program_status` | `"on"` (default): report the chat's state with OSC 7501, to any terminal. `"off"`: do not. [`AW_PROGRAM_STATUS`](07-command-reference.md#environment-variables) goes before it. |

An unknown `osc` or `program_status` value or placeholder is [AW0145](08-error-reference.md#aw0145). A change applies on reload without asking.

## `[[hook]]`

| Field | Meaning |
|---|---|
| `name` | Unique name: lowercase letters, digits, `-` and `_`, at most 64 characters. `:` is reserved for plugin hooks (`<plugin>:<hook>`). Using the name of a default hook is an error unless `replace = true`. |
| `replace` | `true` replaces the hook of the same name from a layer below, such as a default hook, in its place. See [Layers](#layers). |
| `kind` | Optional. A hook joins every kind its component exports (`driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`) as one instance; `kind` narrows it to one kind or a list, such as `kind = ["output", "prompt"]`. Naming a kind the component does not export is an error. A manifest has exactly one driver. |
| `source` | The component in a registry: `aw:<name>@<version>` for aw's own, or `oci://<registry>/<repository>:<tag>` or `…@sha256:<digest>` for any OCI artifact with one `application/wasm` layer. See [Sources](#sources). |
| `path` | Instead of `source`, a component file, relative to the manifest's directory. |
| `sha256` | Optional digest the component must match, as 64 hex digits. |
| `stack` | The named stack the hook belongs to within its kind. Default `main`. |
| `uses` | Binds the hook's imports of other kinds to named stacks, e.g. `uses = { model = "cheap" }`. |
| `config` | Values the component reads through `wasi:config`. |
| `settings` | How the component's settings are exposed: `settings.<key> = { flag, runtime, command }`. See [`settings` and flags](#settings-and-flags). |
| `permissions` | What the component may touch. Nothing by default. |
| `limits` | `{ memory_mb, call_timeout_ms }`. |

### Sources

A hook names its component with exactly one of `source` and `path`; either must be a WASI 0.3 component built for `wasm32-wasip3`.

- `aw:tools-fs@0.3` is shorthand for `oci://ghcr.io/prettysmartdev/aw-tools-fs:0.3`. Each release publishes its components at their full version (`0.3.0`) and at their series (`0.3`), which moves to the latest patch release.
- aw fetches a registry component the first time a manifest needs it, pins its digest in the lock file and caches it under the aw home's cache, shared by every manifest. Later runs use the cache and need no network. `aw update` fetches the tag again and pins whatever it names now.
- Private registries need a token in `AW_REGISTRY_AUTH`; see [Capabilities and limits](04-capabilities-and-limits.md#fetching).

### Stacks

Hooks of one kind stack in manifest order. A middleware component imports and exports its kind's interface: aw links its import to the next hook of the same stack. When a stack runs out, a built-in terminal answers:

| Kind | Terminal answer |
|---|---|
| `input` | no more input: the session ends |
| `context` | the request unchanged |
| `model` | a stream holding one `unsupported` error |
| `prompt` | `unsupported` |
| `output` | nothing is shown |
| `tools` | no tools; a call fails with `invalid-input`: no tools hook has the tool |
| `gate` | deny: no gate allowed the call |

A hook's imports of other kinds go to the head of that kind's `main` stack, or to the stack `uses` names. `uses` applies only to kinds the hook does not join: a middleware's calls of its own kind always go to the next hook of its own stack, so a model hook cannot pass a call to another named model stack. (Calling a named stack chosen at run time is planned, [#16](https://github.com/prettysmartdev/aw/issues/16).) For example, a context hook that summarises with a cheaper model:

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

The tools of one `tools` stack have different names. The model calls a tool by name and the stack's hooks are asked in order, so a second tool of the same name would take the first one's calls or never run. aw lists every tools hook's tools when a session starts and after a reload, and refuses to start, or to reload, when two hooks offer one name ([AW0154](08-error-reference.md#aw0154)): rename one, where its hook has a setting for that, or remove a hook. Listing tools starts what a hook needs to know them, so an MCP server starts with the session, not at the first turn. If a hook comes to offer another hook's tool name while the session runs (an MCP server can change its list), aw keeps the tool with the hook that had it and warns once.

## Default hooks

Unless `[aw] defaults = false`, every manifest gets these hooks, so a manifest only needs a model and the tools it wants. [`examples/aw.toml`](../examples/aw.toml) is a complete agent.

| Name | Kind | Component | Does |
|---|---|---|---|
| `driver` | driver | `aw-driver-default` | Reads a message, asks the model, runs the tools it calls (each checked by the gate) and repeats until the model answers without tools. |
| `input` | input | `aw-input-stdin` | Reads messages at the `›` prompt. |
| `context` | context | `aw-context-basic` | Adds the system prompt. |
| `gate` | gate | `aw-gate-ask` | Asks before each tool call. |
| `ui` | output, prompt | `aw-output-cli` | Renders the chat (streamed Markdown, the thinking spinner and tool lines) and asks questions with a single keypress, as one instance. |

A hook with the same name and `replace = true` replaces a default in place, with its own config; `[aw] remove = ["gate"]` drops one. Each release of aw pins its defaults by digest, so they are verified against the release, not the lock file, and change only when aw is upgraded. A development build with `AW_DEV_COMPONENTS` set loads them from that directory instead, unpinned.

### Settings of aw's components

| Component | `config` | Default |
|---|---|---|
| `aw-driver-default` | `max_steps`: model calls in one turn before it stops; `queued`: when messages you send during a turn reach the model, `"between-steps"` (after the tool results of each step, in the same turn) or `"next-turn"` (each as a turn of its own, after this one); see [Typing while the agent works](02-chatting.md#typing-while-the-agent-works). `reload` controls [when manifest reloads apply](#reloading) and takes `"next-step"` or `"next-turn"`. | `100`, `"between-steps"`, `"next-step"` |
| `aw-context-basic` | `system`: the system prompt; `append_system`: text added after it and after what the context hooks below add, also when `system` is `""` (also with `--append-system`), white space alone adding nothing; `max_tokens`: a cap on each answer | a short assistant prompt; `""`; none |
| `aw-gate-ask` | `allow`: tool names allowed without asking, e.g. `["read_file", "list_dir"]`. An "always" answer in a chat is kept for the session per tool, per caller and per the tool's description and input schema: when an MCP server changes a tool, or another hook starts answering the name with a different tool, the gate asks again. `allow` goes by the name alone. `mode` (also with `--approval`): what happens to a call `allow` does not name, `"ask"` (ask), `"allowlist"` (refuse it) or `"allow-all"` (run it); see [Approval modes](02-chatting.md#approval-modes). | `[]`; `"ask"` |
| `aw-output-cli` | `show_thinking`: stream the model's thinking dim instead of `thought for 6s`; `live_lines`: how many of a running tool's latest output lines to show under its line, from `0` (none; the line still shows the time, status and deadline) to `20`. `aw check` checks only that `live_lines` is an integer: a value out of range is refused when the hook starts. See [Live tool output](02-chatting.md#live-tool-output). | `false`; `5` |
| `aw-status-usage` (not a default: add it, see [The status line](02-chatting.md#the-status-line)) | `show_usage`: show the usage fields after the provider and model (also with `/show-usage` during a session); `fields`: the usage fields, in order, from `tokens`, `cache`, `cost`, `context` (also with `/set usage.fields [...]` during a session); `turn_summary`: print a line after each turn (needs `terminal = true`); `session_summary`: print the totals per model when the session ends (needs `terminal = true`); `prices`: `{ "<model>" = { input = 3, output = 15, cache-read = 0.3, cache-write = 3.75 } }` in US dollars per million tokens, over the model hook's; `context_windows`: `{ "<model>" = 200000 }`, over the model hook's; `jsonl`: a guest path to append one JSON record per completion to (needs an `fs` grant that can write it) | `false`; all four; `false`; `false`; `{}`; `{}`; none |
| `aw-model-anthropic` | `model`, `api_key` (required); `max_tokens`; `effort` (`low` … `max`); `base_url` | `64000`; the model's default; `https://api.anthropic.com` |
| `aw-model-retry` | `attempts`; `delay_ms`, doubled after each retry. Stack it above a model. | `3`; `1000` |
| `aw-tools-fs` | `root`: the directory relative paths are in, as the hook sees it. Tools: `read_file`, `write_file`, `list_dir`, `edit_file`, `delete_file`; their results name files by absolute path, which for a directory granted without `guest` is the path the shell uses. | the first directory granted |

aw also ships components that are not defaults; add them as hooks. [`examples/`](../examples) has a manifest for each.

| Component | `config` | Default |
|---|---|---|
| `aw-model-openai` | `model` (required); `api_key`; `base_url`, ending in `/v1`; `max_tokens`; `reasoning_effort` (`minimal` … `high`); `provider`, the name usage reports (`ollama` from the Ollama preset). Speaks the Chat Completions API of OpenAI and of compatible servers such as Ollama, vLLM and LM Studio. | no key; `https://api.openai.com/v1`; the server's limit; the model's default; `openai` for OpenAI, `ollama` on Ollama's port, else the server's host |
| `aw-tools-shell` | `shell`: the program and arguments a command line follows; or, instead, `program`: one program, and any arguments that come first, that it runs directly with the model's arguments, each as one argument and through no shell; `name`: the tool's name; `cwd`. With `shell` the tool takes a `command` string; with `program` it takes `args`, a list. Needs `process = ["sh"]`, or the program. | `["sh", "-c"]`; none; `shell`, or the program's file name with `program`; the first directory granted |
| `aw-mcp` | `mcpServers`: servers in the `mcp.json` format; `file`: an `mcp.json` in a granted directory; `timeout_ms` per request; `trust_hints`: the names of the servers whose hints say whether a tool's calls can be repeated (see [MCP servers](#mcp-servers)). Tools are named `<server>__<tool>`. From one server it takes at most 256 tools over at most 32 pages of its list, 8 KiB of each tool's description, and per tool result 256 KiB of text and 8 MiB of images and other binary content; what is cut is said in the result or logged. | none; none; `60000`; `[]` |
| `aw-context-compact` | `threshold`: estimated tokens (4 characters each) above which older turns are summarised; `keep_turns`: the latest user turns always sent as they are. Summarises with the model stack it `uses` and replaces the conversation with the summary and the kept turns. The summary is stored as a user message, the only role there is for it, that starts by saying it was written by a model and is context, not the user's words, with the text between `<summary>` tags; so it needs `permissions = { conversation = "write" }`. | `100000`; `2` |
| `aw-context-system` | `text`: a system prompt, as written; or, instead, `file`: a UTF-8 file of at most 64 KiB to read it from, an absolute path or one relative to the first granted directory; `required`: whether a file that is missing or cannot be used fails the request. Needs a read-only `fs` grant of the file's directory; `text` needs none. See [Prompts from files](#prompts-from-files). | none; none; `true` |
| `aw-openresponses` | `approvals`: who answers gate questions in `aw -s`, `"deny"` or `"client"`. Serves the agent over stdin and stdout with Open Responses, as input, context, output and prompt; needs `permissions = { stdio = true }`, and `conversation = "write"` for a first request that carries earlier messages. See [Serving an agent over stdio](02-chatting.md#serving-an-agent-over-stdio). | `"deny"` |
| `aw-skills` | `dirs`: where skills are looked for, each relative to every granted directory or absolute; `allowed_tools`: let an active skill's `allowed-tools` skip the gates below, for skills in `trusted_dirs` only (experimental); `trusted_dirs`: skill directories outside the project, as absolute paths, whose skills win a name clash and may use `allowed-tools`; `tools`: the tool each `allowed-tools` name stands for; `catalog`: list the skills in the system prompt, else in the `skill_activate` tool's description; `max_body_bytes`: the most of a skill's instructions sent. Context, tools, gate and commands in one instance; see [Skills](#skills). Needs an `fs` grant of each directory to read. | `[".agents/skills", "skills"]`; `false`; `[]`; `Read` → `read_file`, `Write` → `write_file`, `Edit` → `edit_file`, `Bash` → `shell`; `true`; `65536` |
| `aw-tools-fetch` | `allow`, `deny`: URL or host patterns, such as `https://docs.rs/*` or `*.github.com`, that narrow the grants (`deny` first); `methods`; `max_bytes`, the largest body `fetch` reads; `max_download_bytes`; `max_output_bytes`, the largest answer; `timeout_ms`; `redirects`; `downgrade`, follow `https` → `http` redirects when `http` is granted; `user_agent`; `headers`: `{ "<host>" = { "<name>" = <value or secret> } }`, sent only over `https` to that exact host and port (`"api.example.com"` is port 443, `"api.example.com:8443"` names another), never over `http`; `headers_from_model`, let the model set `Authorization`, `Cookie`, `Host` and `Proxy-*`. Tools: `fetch` and `download`; see [Web access](#web-access). Asks for `http = ["*:443"]` and a read-write `fs` grant. | `[]` (everything granted); `[]`; `["GET", "HEAD"]`; 5 MiB; 100 MiB; 100 KiB; `30000`; `5`; `false`; `aw-tools-fetch/<version>`; `{}`; `false` |
| `aw-tools-manifest` | none. Tools: `manifest_show`, `manifest_available`, `manifest_reference`, `manifest_add_hook`, `manifest_remove_hook`, `manifest_set_config`, `manifest_set_permissions`, `manifest_set_limits`, `manifest_move_hook`, `manifest_bind`, `manifest_preview`; command `/manifest [undo]`. Lets the model change the agent; needs `permissions = { manifest = true }`. See [Edits from the agent](#edits-from-the-agent). | |
| `aw-journal` | `url` (required): where your journal service listens; `token`: a secret sent as `Authorization: Bearer`, which also tells the service which run this is; `plain_http_host`: the one `host:port` off this machine to which the token may be sent over plain `http`, **unencrypted** (see [Restarting a killed run](#restarting-a-killed-run)); `record`: which calls are recorded, `"model"`, `"tools"` or both; `history`: start each request to the model with the messages the service has from before this run (see [Carrying a conversation on](#carrying-a-conversation-on)); `timeout_ms`: how long the service has to answer a request, retries included. Records each model and tool call with a service you run, so a killed `aw -p` run can be started again. Needs the service's address in `http`, and `schemes = ["http"]` for a plain `http` one. See [Restarting a killed run](#restarting-a-killed-run). | none; none; none; `["model", "tools"]`; `false`; `30000` |

`delete_file` removes one file; it refuses directories and reports an error if the path is missing. It unlinks a symbolic link itself without following it, leaving its target unchanged. Deletion needs a read-write `fs` grant and passes through the gates. The tool does not specially protect the manifest or other named files: if granted access, it can delete them. Manifest reloads remain subject to the host's approval rules.

#### One program or a shell

`aw-tools-shell` grants either a whole shell or one program. With the default `shell = ["sh", "-c"]` and `process = ["sh"]`, the model's `command` is a shell command line, so it can run anything `sh` can. With `program`, only that program starts, with the arguments the model chooses; quotes, globs, pipes and `;` reach it as plain text, so no argument can start another program:

```toml
[[hook]]
name = "cargo"
kind = "tools"
source = "aw:tools-shell@0.3"
config = { program = ["cargo"] }
permissions = { process = ["cargo"], env = ["PATH", "HOME"], fs = [{ host = "{cwd}", mode = "rw" }] }
limits = { call_timeout_ms = 600000 }
```

The model then calls `cargo` with `{"args": ["build", "--release"]}`. A program can still run other code with your rights (`cargo run`, build scripts and tests do), so the default gate asks before each call either way. A command past `call_timeout_ms` is killed with everything it started. A command that ends, such as `npm run dev > dev.log &`, leaves its background jobs running and answers at once with the output so far; what they print later is not kept unless they write it to a file. Two hooks of this component need different `name`s, since a tool name is answered by the first hook that has it.

#### Ollama

`aw-model-openai` reaches Ollama at `base_url = "http://localhost:11434/v1"` with `permissions = { http = ["localhost:11434"], schemes = ["http"] }` and no key: Ollama speaks plain HTTP, which only hooks granted the `http` scheme may use. `aw init` and `aw add` write both grants for the Ollama preset. Ollama differs from OpenAI in ways to know:

- It cuts requests longer than its context length, a few thousand tokens by default, without an error. Start it with a larger `OLLAMA_CONTEXT_LENGTH` and add `aw-context-compact` with a `threshold` below it.
- A model that is not pulled fails with the `ollama pull` command to run; a server that is not running fails with `ollama serve`.
- Only models trained for tool calls (such as Qwen 3 and Llama 3.1) can use tools.

#### Prompts from files

`aw-context-system` adds a system prompt to each request: a literal `text`, or the contents of a `file`. `aw init` and the first run add it for the project's `AGENTS.md` when you let the agent edit files:

```toml
[[hook]]
name = "project"
source = "aw:context-system@0.3"
config = { file = "AGENTS.md", required = false }
permissions = { fs = [{ host = "{cwd}", mode = "ro" }] }
```

Add another entry for another prompt, such as one your team shares:

```toml
[[hook]]
name = "team-prompt"
source = "aw:context-system@0.3"
config = { file = "/home/me/prompts/team.md" }
permissions = { fs = [{ host = "/home/me/prompts", mode = "ro" }] }
```

- **Order.** The prompts come in manifest order, before the default prompt of `aw-context-basic`. The text goes in as it is, with no variables; white space alone adds nothing.
- **Edits.** The file is read for each request, so an edit, or a file that appears during a session, applies from the next one.
- **When the file cannot be read.** By default the request fails, with the path and the reason. With `required = false` a missing file is ignored, and one that is there but cannot be used (not UTF-8, larger than 64 KiB, not readable) is left out with one warning per session. A file is never cut.
- **Where.** Only the file named is read: there is no search in parent directories. It must be in a directory the entry grants, else the error names the grant to add; a symbolic link that leads out of the directory is not followed. A directory granted through a symbolic link is seen at its real path, so write that path in `file`, or a relative one.

What a repository's `AGENTS.md` says is [untrusted input](04-capabilities-and-limits.md#project-instructions).

#### Skills

`aw-skills` serves [Agent Skills](https://agentskills.io/specification): directories with a `SKILL.md` whose frontmatter has a `name` and a `description`. [`examples/skills.toml`](../examples/skills.toml) adds it.

- **Where.** For each granted directory, in grant order, it looks in each relative `dirs` entry under it, then in the granted directory itself, then in each absolute `dirs` entry; so a grant of `{cwd}` finds `.agents/skills/*/SKILL.md` and `skills/*/SKILL.md`, and a grant of `{home}/.agents/skills` finds the skills in it. When two skills share a name the first found is used and `/skills` names the other; the directories in `trusted_dirs` are looked in first, so a skill you keep outside the project is never replaced by one of the same name that a repository brings. Files are read again when they change, so an edited skill applies from the next step.
- **Loading.** The system prompt lists each skill's name, description and location. The model loads a skill with the `skill_activate` tool, and reads the files in its directory with `skill_read`; `/<skill> [request]` loads it for you and sends the request. An active skill's instructions stay in the system prompt for the rest of the session, so `aw-context-compact` never summarises them; `/skills off [name]` unloads them.
- **Lenient.** A skill whose name does not match its directory, has characters the specification does not allow, or is too long, or whose frontmatter has unknown fields, still loads, with a warning that `/skills` repeats. One with no description or frontmatter that does not parse is skipped. A skill whose name is not a valid command name has no `/<skill>` command.
- **`allowed-tools`.** With `allowed_tools = true`, an active skill's `allowed-tools` allow matching calls without asking, for skills in `trusted_dirs` only: `trusted_dirs = ["/home/me/.agents/skills"]` names, by absolute path, skill directories outside the project. The hook cannot tell which granted directory is the project, so it honours no `allowed-tools` until you name the others; never name a directory that a repository you clone, or a tool the model can call, writes. `Read` and the other names `tools` maps allow every call of that tool, and `Bash(git:*)` allows `shell` commands that start with `git` and contain none of `;`, `&`, `|`, `` ` ``, `$`, `<`, `>`, `(`, `)` or a line break. A prefix rule trusts the program's whole command line: `Bash(git:*)` also allows `git -c alias.x='!cmd' x` and `Bash(find:*)` allows `find -exec`, which run other programs without a shell, so allow a prefix only for a program you would let run anything. A bare `Bash` would allow every command and is never a rule. A name `tools` does not map, and a bare `Bash`, are ignored and listed by `/skills`. Activating a skill that would allow calls asks first and lists each rule (`? Activate the skill pdf? It asks to run these without asking, for the rest of the session:`): `y` activates it with those rules, `k` activates it and keeps asking, `n` (the default) does not activate it. The rules you approved are the ones used for the rest of the session: editing the skill's `SKILL.md` changes its instructions at once, and its rules only when the skill is activated, and approved, again. `/skills` shows what each active skill allows, and `/skills off` ends it. The gate sits where the `skills` entry is, above the default `ask` gate. Turning this on lets the skills you install decide what runs without asking. Since the entry is a gate, any change to its config is a widening reload.
- **Deleting files.** The default `tools` mapping has no name for `delete_file`; calls still pass through the gates unless a mapping is configured.
- **Scripts.** A skill's scripts run only through the tools you add, such as `aw-tools-shell`, through the gates as any other call.

#### Web access

`aw-tools-fetch` gives the model web access as two tools, through the gates like any other: `fetch` answers with a page as text (HTML as Markdown, without scripts, styles, navigation and footers, links made absolute; JSON pretty-printed; binary content refused), and `download` saves a body to a file in a granted directory, written to a temporary file and renamed, with its size and SHA-256. Neither is a default: add it when the agent should reach the web.

```toml
[[hook]]
name = "fetch"
source = "aw:tools-fetch@0.3"
config = { allow = ["https://docs.rs/*", "https://*.github.com/*"], methods = ["GET"] }
permissions = { http = ["docs.rs:443", "*.github.com:443"], fs = [{ host = "{cwd}", mode = "rw" }] }
```

- **Grants are the boundary.** Only the hosts in `http`, over `https`, and never an address that is not public unless the host is granted by name ([Capabilities and limits](04-capabilities-and-limits.md#grants)). `allow`, `deny` and `methods` only narrow that. Each redirect is a new request, checked again, up to `redirects`.
- **One spelling per URL.** A URL is made canonical before it is checked, and the canonical form is what is requested: the scheme and host in lower case, no trailing dot after the host, no default port (`:443` for `https`, `:80` for `http`), `.` and `..` path segments resolved, `//` in the path collapsed, and `%XX` escapes of letters, digits, `-`, `.`, `_` and `~` decoded. So a `deny` of `https://h/private/*` also refuses `https://h:443/private/x`, `https://h//private/x`, `https://h/%70rivate/x` and `https://h/public/../private/x`. The path of a `file:` URL is decoded whole and normalised, and that path is what `allow` and `deny` see and what is read: write `file:///work/.env`, not an escaped form. Write patterns in the canonical form too; a default port or a trailing dot in a pattern's host is dropped for you. Matching ignores case.
- **Other schemes.** Plain HTTP needs `schemes = ["http"]` beside the host in `http`, the only scheme to grant. `file:` URLs read files only within the directories `fs` grants, and `data:` URLs are decoded with no grant at all. `ftp:` is not supported: it needs raw sockets, which no hook is granted; nor is any other scheme.
- **Secrets.** `headers` values may be [secrets](#secrets), as in `{ "api.github.com" = { Authorization = { env = "GITHUB_TOKEN", format = "Bearer {}" } } }`. The model never sees them, and they go only over `https` to that host and port, never across a redirect to another: `"api.github.com"` means port 443, `"api.example.com:8443"` names another port, and `https://` may be written before either. They are never sent over plain `http` across the network, also when `http` is granted; a service on this machine takes them under a key that says so, such as `"http://localhost:8080"`. A value with a line break or another ASCII control character other than tab is refused before anything is sent.
- **Repeating a call.** While `methods` allows only `GET` and `HEAD`, as by default, the [effect](05-writing-hooks.md#saying-whether-a-call-can-be-repeated) of `fetch` is `pure`: in a [restarted run](#restarting-a-killed-run), a fetch that was cut off may be made again. That holds for every URL, so leave out of the grants, or `deny`, an address where a plain `GET` triggers something, such as some webhooks. With any other method `fetch` is `once`, and `download` always is.
- **Untrusted text.** An answer starts with the URL it came from and says it is web content. Nothing else stops a page from carrying instructions: keep a gate in front of tools that act.

#### MCP servers

`aw-mcp` reads server entries in the Agent Plugins `mcp.json` format: `{ type = "stdio", command, args, env, cwd }` or `{ type = "streamable-http", url, headers }`. Values anywhere in an entry may be [secrets](#secrets), such as `headers = { Authorization = { env = "MCP_TOKEN", format = "Bearer {}" } }`. A relative `file` is a path in the hook's first granted directory and one starting with `/` is a path as the hook sees it; a `file` with a `..` part is not read, with a warning. A stdio server's `command` must be granted in `permissions.process` and an HTTP server's host in `permissions.http`. A stdio server runs in its `cwd`, a path inside a granted directory, or else in the hook's first granted directory, so `aw-mcp` needs an `fs` grant to start one; its `env` may not set variables that make the server load or run other code, such as `PATH` or `NODE_OPTIONS`. An HTTP server's `url` in a plugin's `mcp.json` must use `https`, except for `localhost` and the loopback addresses `127.0.0.0/8` and `[::1]`, written as addresses: a name that merely starts with `127.` is not one. An entry with an unknown field or type, or a server that does not start, is skipped with a warning and the others work.

Every MCP tool's [effect](05-writing-hooks.md#saying-whether-a-call-can-be-repeated) is `once`: a call is not known to be safe to repeat. A server can send the hints `readOnlyHint` and `idempotentHint` with a tool, but nothing checks them, so they count only for the servers you name in `trust_hints`:

```toml
config.mcpServers.docs = { type = "streamable-http", url = "https://mcp.example.com/mcp" }
config.trust_hints = ["docs"]
```

For a server on the list, `readOnlyHint` makes a tool `pure` and otherwise `idempotentHint` makes it `idempotent`. The list also takes the names of servers that come from `file`. It is read only from the hook's `config` in the manifest: a `trust_hints` in an `mcp.json` counts for nothing, and a plugin cannot set it for its servers, so no server vouches for itself. An effect grants nothing: the gate asks about these tools as about any other.

In a manifest aw asks about before it runs (`./aw.toml`, or a path in `$AW_MANIFEST`), the `file` of a hook that may start programs is part of what you approve: `Trust this manifest?` lists each server it names, as `mcp: mcp servers from .mcp.json: memory: npx -y memory`, and aw asks again when the file's contents have changed: at the next start, at a reload, and when you type `/reload`, even if the manifest itself is as it runs. Until you say yes the changed file starts nothing: aw does not start the hook with it, whether the hook starts for the first time, again after a failure, or because `/set` changed one of its settings ([AW0238](08-error-reference.md#aw0238)); a hook that is already running keeps the servers it read before. Without a chat nobody can be asked, so such a reload is refused ([AW0230](08-error-reference.md#aw0230)). See [Which manifest](07-command-reference.md#which-manifest).

#### Restarting a killed run

`aw-journal` records each model and tool call of a run with a small HTTP service that you run. If aw is killed, start it again with the same prompt: the calls that had finished are replayed from the service instead of being made again, and the run carries on from there. No answer the service has stored is paid for twice, and no message whose result it has stored is sent again.

```toml
[[hook]]
name = "journal"
source = "aw:journal@0.3"
config = { url = "http://127.0.0.1:7071", token = { env = "JOURNAL_TOKEN" } }
permissions = { http = ["127.0.0.1:7071"], schemes = ["http"] }
```

The service sees everything the model sees, so it is as sensitive as the conversation. aw does not come with one: [The journal protocol](10-journal-protocol.md) says how to write it and has a complete example, and [`examples/journal.toml`](../examples/journal.toml) is an agent that uses it.

- **Put it first.** The hook records the calls that reach it, so its entry goes above every model and tools hook. `aw check` [warns](07-command-reference.md#output) when one stands above it. It records one model stack and one tools stack: calls to another named [stack](#stacks) are not recorded, and are made again in a restarted run.
- **One token for each `aw -p` run.** Model calls are numbered from 1 in each session, so the token is all that tells two runs apart. To restart a killed run, use its token again. For a new task, take a new token, or the service sees the first call ask for something else.
- **Chats are recorded, but cannot be restarted from the journal.** It replays calls, not the lines you typed, and a call you stopped with Ctrl-C has no result in it. After you stop a model answer that has stalled, the next model call may also take the next number, so the numbers need not match in a second session. To carry on a chat, use [`aw --resume`](07-command-reference.md#aw-run), or start a new session that [carries it on](#carrying-a-conversation-on).
- **What you see.** A replayed tool call says so on its line, after the status it had: `ok (replayed, 0.0s)` or `failed (exit 101, replayed, 0.0s)`. A replayed answer appears at once. The gates judge a replayed call like any other, so a restarted run needs the same approvals.
- **A call that was cut off.** When a call was running as aw was killed, nobody knows whether it did its work. The service decides by the tool's [effect](05-writing-hooks.md#saying-whether-a-call-can-be-repeated): one that only reads can run again, one that says a repeat leaves the same result, such as `write_file`, can run again unless another tool call finished after it began, and for one such as a shell command the model is told that it may have taken effect, and to check first. [What the service decides](10-journal-protocol.md#what-the-service-decides) has the rules.
- **A run without its journal stops.** If the service cannot be reached or refuses, the call does not run; if a result is refused or cannot be stored within `timeout_ms`, it is not used. When that happens around a tool call, the hook refuses every later call of the session, also if the service comes back, so `aw -p` ends with an error. The same happens when the hook itself fails during a tool call, for example over its memory limit. Start the run again with the same token.
- **A session killed during a tool call cannot be resumed.** That is from just before the hook asks the service about the call until its result is stored, or, for a replayed call, taken over. The hook cannot tell what became of the call, so with [`aw --resume`](07-command-reference.md#aw-run) it refuses every call. A session ended with Ctrl-C while a tool runs may be refused in the same way, since the hook is not always told in time that the call is over. Start an `aw -p` run again instead, and a chat as a new session with a new token.
- **End the old process before you start a run again elsewhere.** The service keeps the first result it gets for each call, so the attempts cannot overwrite each other, but it cannot stop a tool that is already running.
- **Compaction and a system prompt that changes.** List `aw-context-compact` after the hooks whose system prompt can change between a run and its restart, such as an `aw-context-system` that reads an `AGENTS.md` the run edits. Listed before them, it counts their prompt towards its `threshold`, so the restarted run can compact at another point, and its calls then differ from the recorded ones and are refused.
- **Files are not restored.** A replayed `write_file` writes nothing. Restart where the files are as the killed run left them.
- **Another `url` or `token` in the middle of a session**, as when you resume it, starts a second journal. It gets the whole conversation with the next model call, and the calls from then on. The earlier calls are only in the first one, so neither can restart the run.
- **`record`** with only one kind keeps a record, but a restart needs both: a model that is asked again gives its tool calls new ids, so none of the stored ones match.
- **The token** goes only over `https`, or to this machine: aw refuses a plain `http` `url` on another machine when `token` is set, unless `plain_http_host` names it. It appears in no message or log.
- **Warning: `plain_http_host` sends the token unencrypted.** Anyone on the network path to that host can read it, and with it the run's journal: everything the model saw. Everything else in the requests is readable too, as with any plain `http` `url`. Use it only on a private network, or a sandbox's own link to its host, and prefer `https`. It names one host and port, without a scheme, path or pattern, and the `url` has to have exactly those: another port, a trailing dot or the machine's address instead of its name is refused; only letter case does not matter. It grants nothing, so the hook still needs both permissions:

  ```toml
  config = { url = "http://journal.internal:7071", plain_http_host = "journal.internal:7071", token = { env = "JOURNAL_TOKEN" } }
  permissions = { http = ["journal.internal:7071"], schemes = ["http"] }
  ```

- **Large results.** The hook holds a call's whole input and output in memory, several times over while it sends them. With results of tens of megabytes, raise its [`limits.memory_mb`](04-capabilities-and-limits.md). It also keeps the last four conversations it sent, so that each model call sends the service only what is new: a tool's result goes there once.

#### Carrying a conversation on

`aw --resume` needs the session's files, so it works on the machine that has them. With `history = true`, `aw-journal` lets a new session anywhere carry on a conversation the service knows: it asks the service for the earlier messages and puts them before the session's own in each request to the model.

```toml
config = { url = "http://127.0.0.1:7071", token = { env = "JOURNAL_TOKEN" }, history = true }
```

```sh
JOURNAL_TOKEN=trip-7c1e.1 aw -p "find three hotels near the station"
JOURNAL_TOKEN=trip-7c1e.2 aw -p "book the second one"    # also on another machine
```

- **A new run, with its own token.** A session that carries a conversation on records its calls under its own token, and its model calls are numbered from 1. If it is killed, start it again with that same token.
- **The service decides what the history is**, from the token. The one above is the scheme of the [example service](10-journal-protocol.md#the-example-service), where run `.2` carries on run `.1`; the protocol sets none.
- **It crosses once.** The service sends the history when the run starts, and the run does not send it back: its model calls [name it](10-journal-protocol.md#get-v1history).
- **Only requests have it.** The earlier messages are not written into the session: they are not shown, and are not in its files. A session you carry on with `aw --resume` keeps the token it began with, or it may get its own messages again as history.
- **A tool call without a result** at the end of the history is not made again. The model is told that it failed: "This call was cut off before its result was stored. It may have taken effect. Check before you try it again." A service that knows that the call never began can say `not run: the session ended before this call finished` instead, as the example service does.
- **Put it above `aw-context-compact`**, which replaces the messages of a request that has grown too long: from above the journal it would drop the history too. Below it, it counts and summarises the messages of this session only, so the model always gets the history whole, and [shortening a long one](10-journal-protocol.md#get-v1history) is up to the service. `aw check` does not warn about this order.
- **No history, no answer.** When the service does not give it, or gives something this aw cannot read, the turn fails before the model is asked. It is asked for once, before the first request, and again only when the hook is started anew, as after a reload.
- **Files are not carried over**: the model is told what the earlier run did, so bring the files along if the task needs them.

A chat works the same way: it starts from the earlier messages, though it does not show them.

### `config`

Each key becomes one `wasi:config` value. Strings are passed as they are; other values (numbers, booleans, arrays, tables) are passed as JSON. A key that takes any value therefore cannot tell a string from the JSON it spells: a component built with `aw-sdk` reads `"true"` as `true` and `"123"` as a number. To keep such a string a string, write its JSON, quotes included: `'"true"'`. This is only so for the keys of `config` itself: inside an array or table every value keeps its type.

A component built with `aw-sdk` declares the config keys it reads, and all of aw's components do. `aw inspect <component>` lists them under `config`, with what each takes, its default, where it takes secrets, an example for a structured key, and what it does. aw checks a hook's `config` against them, at every depth, before the hook starts: at start, at a reload and before a manifest edit is written.

| A key takes | Write | aw checks |
|---|---|---|
| a string; true or false; a whole number; a number | `"text"`; `true`; `3`; `0.5` | its type (a whole number is also a number) |
| one of `"a"`, `"b"` | `"a"` | that it is one of them |
| a list | `["a", "b"]` | each item, against the items' type |
| a table of names to *T* | `{ "any name" = <T> }` | each value, against *T*; the names are yours |
| a table of `k1` and `k2` | `{ k1 = …, k2 = … }` | only those keys, each against its own type, and that the required ones are there |
| a string or a secret | `"text"` or `{ env = "NAME" }` | that it is a string or a [secret reference](#secrets) |
| any value | anything | nothing inside it, which the component reads itself |

A *table of names* is free-form: its keys are names you choose, such as the hosts of `aw-tools-fetch`'s `headers` or the models of `aw-status-usage`'s `context_windows`. A *table of keys* is closed: a key it does not list is refused. `aw-status-usage`'s `prices` is a table of model names to tables of `input`, `output`, `cache-read` and `cache-write`, so in `prices = { "claude-opus-5-5" = { input = 5, output = 25, cache_read = 0.5 } }` the misspelt `cache_read` is refused, naming the table `prices.claude-opus-5-5` and the keys it takes.

At the top of `config`, a key the component does not read, a value of the wrong type (`program = "cargo"` where a list is taken) or a missing required key is refused with [AW0146](08-error-reference.md#aw0146). Inside a table or list, a key the table does not take is [AW0147](08-error-reference.md#aw0147), and a value of the wrong type, a value that is not one of those taken or a missing key is [AW0148](08-error-reference.md#aw0148). The message names the value by its path: keys joined with `.`, a list item as `[i]`, and a key with other characters than letters, digits, `-` and `_` quoted, as in `headers."api.github.com".Authorization` or `fields[2]`. The error points at the value in the manifest, and its fix shows it written right.

A component with no `config` declaration is passed its config unchecked, except for its [secret references](#secrets).

#### Secrets

A secret is not written in the manifest. A *secret reference* in its place reads an environment variable when aw starts:

```toml
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
```

A reference is a table of exactly `env`, the variable's name, and optionally `format`, a text with one `{}` where the value goes:

```toml
[[hook]]
name = "fetch"
kind = "tools"
source = "aw:tools-fetch@0.3"
config = { headers = { "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer {}" } } } }
permissions = { http = ["api.github.com:443"], fs = [{ host = "{cwd}", mode = "rw" }] }
```

With `GH_TOKEN` set to `ghp_x`, the hook gets the header `Authorization: Bearer ghp_x`, sent to `api.github.com` only.

- **`format`** is literal text: `{}` is the value, `{{` and `}}` are a literal `{` and `}`, and any other brace is refused. It holds exactly one `{}`, no control characters (no line break or tab, so it cannot split a header), and at most 256 bytes; `format = "{}"` is the same as none. An invalid `format` is [AW0151](08-error-reference.md#aw0151), found before the variable is read. The variable's value is put in as it is: the component checks it, as `aw-tools-fetch` refuses a header value with a line break.
- **Malformed references are refused.** At a secret position, a table such as `{ env = "GH_TOKEN", prefix = "Bearer " }` is refused ([AW0149](08-error-reference.md#aw0149)), never passed on as plain text. Case mistakes such as `Env` and non-string variable names are refused too, including inside opaque values that accept secrets. An MCP server's `env` dictionary remains data, with each value checked recursively. A table with a string `env` (case mistakes included) and a non-string `format` is refused before either could read a variable. Ordinary maps and opaque values without secrets may otherwise contain literal `env` keys; an exact reference shape is still a reference and is refused there.
- **Only where the component takes one.** A component declares where its config takes secrets: a key that takes *a string or a secret*, at any depth, such as the model components' `api_key` or every header value of `aw-tools-fetch` (`headers.*.*`), or a value it reads as a whole with secrets anywhere in it, such as each server of `aw-mcp` (`mcpServers.*.**`). `aw inspect` shows them, as `secrets at headers.*.*`. A reference anywhere else is refused with [AW0150](08-error-reference.md#aw0150), whose fix lists them, so a secret never goes where the component did not mean to hold one. A component with no `config` declaration takes references anywhere.
- **Read when aw starts.** An unset variable stops `aw run` before any hook starts ([AW0114](08-error-reference.md#aw0114)), pointing at the reference. `aw check`, `aw update` and `aw trust` start no hook and need no variable; `aw check` warns about each one that is not set. The hook whose config names it gets only the final text: never the variable's name or the `format`. A secret never reaches the hook's environment, the lock file, logs or error messages. Templates are redacted from manifest diffs and Debug output; diagnostics for a manifest containing a template keep file locations but omit source excerpts. TOML syntax errors also omit excerpts because the host cannot reliably inspect malformed text for templates.

`aw check` lists each hook's references by path, never their values: `config headers."api.github.com".Authorization reads $GH_TOKEN`. A reference at a new path, or one reading a new variable, is a widening change when the manifest [reloads](#reloading).

### `settings` and flags

Some config keys are *settings*: the component declares them (`aw inspect` lists them under `settings`), and they get a flag, such as `--model`, and, when they may change during a session, a slash command, such as `/model` (see [chatting](02-chatting.md#typing)). The defaults declare these:

| Component | Setting | Flag | Command |
|---|---|---|---|
| `aw-model-anthropic` | `model`; `effort` (`low` … `max`) | `--model`; `--effort` | `/model`; `/effort` |
| `aw-model-openai` | `model`; `reasoning_effort` (`minimal` … `high`) | `--model`; `--effort` | `/model`; `/effort` |
| `aw-gate-ask` | `mode` (`ask`, `allowlist`, `allow-all`) | `--approval` | none: fixed for the session |
| `aw-context-basic` | `append_system` | `--append-system` | none: fixed for the session |

A setting's value comes from, lowest first: the component's default, the manifest's `config`, a flag, and a change made in the chat. Flags apply to `aw` and `aw run`, before the word `run` or after it, and `aw --help` lists those of your manifest under "From your manifest". A value from a flag or the chat is checked against the setting's type and against what its config key takes, at every depth, before anything starts ([AW0138](08-error-reference.md#aw0138)), and is always literal: `--model '{ env = "X" }'`, or any value with an `env` key at any depth, is refused ([AW0139](08-error-reference.md#aw0139)). A key that takes secrets is never a setting. On reload, a run-time value is retained only if it also fits the new nested schema. `aw check` lists each hook's settings, their values, and where each comes from.

A hook's `settings` table changes how one of its settings is exposed:

```toml
[[hook]]
name = "llm"
source = "aw:model-anthropic@0.3"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
settings.model = { flag = false }                    # no --model
settings.effort = { runtime = false, command = "e" } # fixed for the session; /e
```

`flag` and `command` take `false` to hide, `true` for the component's own name, or another name. `runtime = false` locks a setting for the session; a manifest can lock, but never let a setting change at run time that its component does not allow ([AW0137](08-error-reference.md#aw0137)). Naming a key the component does not declare is [AW0133](08-error-reference.md#aw0133).

A hook in a named stack, such as a model only a summariser `uses`, gets no flags or commands unless its `settings` entry names them; `/set <hook>.<key>` still changes it. Two hooks that claim the same flag or command, such as two model hooks in the main stack both offering `--model`, are an error that `aw check` reports ([AW0134](08-error-reference.md#aw0134)). `[aw.aliases]` gives the name to one: `name = "hook.key"` for a setting's flag and command, `name = "hook:command"` for a hook's own command.

```toml
[aw.aliases]
model = "llm.model"       # --model and /model change llm's model
dream = "tone:dream"      # /dream runs the tone hook's
```

The other hook keeps its setting as `/set <hook>.<key>` and its command as `/<hook>:<command>`. No setting or alias may take a name aw uses itself, such as `--manifest` or `/set` ([AW0136](08-error-reference.md#aw0136)). Settings never change what a hook may touch: they are config only.

The default gate and context hooks claim `--approval` and `--append-system`, so a manifest or plugin that adds a second `aw-gate-ask` or `aw-context-basic` beside them needs such an entry: `approval = "gate.mode"`, `append-system = "context.append_system"`.

### `permissions` and `limits`

What a hook may touch and how much it may use. Nothing is granted by default. [Capabilities and limits](04-capabilities-and-limits.md) has every grant, limit and what a component gets without any.

```toml
permissions = { fs = [{ host = "{cwd}", mode = "rw" }], http = ["api.example.com:443", "*.example.org:443"], schemes = ["http"], env = ["LANG"], process = ["git"], conversation = "write", status = 1, terminal = true, manifest = true, stdio = true }
limits = { memory_mb = 128, call_timeout_ms = 60000 }
```

An `fs` grant has these fields:

| Field | Meaning |
|---|---|
| `host` | The directory to grant. `{cwd}` is the directory aw was started in, `{home}` your home directory ([AW0161](08-error-reference.md#aw0161) if aw cannot tell it), and `{add-dir}` every directory given with `--add-dir` (see below); any other `{…}` is an error ([AW0160](08-error-reference.md#aw0160)). A relative path is relative to the manifest's directory. It must exist ([AW0404](08-error-reference.md#aw0404)). |
| `guest` | Optional. The absolute path the hook sees the directory at. Left out, the hook sees it at its host path with symbolic links resolved, the path `pwd` prints there, so the files a tool names are the ones the shell and the programs it starts name. A directory whose path is not UTF-8 or does not start with `/` (as on Windows) needs a `guest` ([AW0143](08-error-reference.md#aw0143)). Two grants of one hook may not share a guest path ([AW0144](08-error-reference.md#aw0144)). |
| `mode` | `ro` (default) or `rw`. |

A grant of `{add-dir}` lets the hook use the directories you give a run with [`--add-dir`](02-chatting.md#working-in-more-directories):

```toml
permissions = { fs = [{ host = "{cwd}", mode = "rw" }, { host = "{add-dir}", mode = "rw" }] }
```

- `{add-dir}` is the whole `host`, without `guest`, once per hook ([AW0110](08-error-reference.md#aw0110)): the hook sees each directory at its own path.
- `mode` holds for every one of them. Without the flag the grant gives nothing, and a hook without the grant gets nothing from the flag.
- The directories come after the hook's other grants wherever the entry stands, so relative paths and programs still start in the first directory you granted. One the hook is granted already keeps the grant the manifest names, also when that is `ro`.
- The grant is one of its own: gaining it, or going from `ro` to `rw`, is a [widening](#reloading) change even in a run without the flag, shown as `fs any directory given with --add-dir (read-write)`. `aw check` and the question about [trusting a manifest](#manifests-you-didnt-choose) show the same line. You approve the grant, not the directories, so another run with other directories does not ask again.

A granted program runs natively, outside the sandbox, with your rights: grant only programs you would run yourself.

## Layers

A manifest is the top of a stack of layers, each adding hooks to the ones below it. Today there are three, from the bottom:

1. the release's default hooks (unless `defaults = false`);
2. the plugins the manifest loads, in `[[plugin]]` order (see [Plugins](#plugin));
3. the manifest.

Bases a manifest `extends` and an agent's overrides are not available yet; they will be layers of the same stack, below the manifest (bases) and above it (overrides), with the same rules. Settings changed by flags or in the chat are not a layer of hooks: they change only the config of hooks already there.

Each layer changes the ones below in only three ways:

- **Add.** A hook with a new name joins its stacks above the hooks below it.
- **Replace.** A hook with `replace = true` takes the place of the hook of the same name below it, keeping its position in its stacks, and starts with its own config, permissions and limits. A name already used below without `replace = true` is an error ([AW0118](08-error-reference.md#aw0118)); `replace = true` on a name nothing below has is one too ([AW0119](08-error-reference.md#aw0119)).
- **Remove.** `[aw] remove = ["name", …]` drops hooks from the layers below. Naming a hook none of them has is an error ([AW0119](08-error-reference.md#aw0119)).

```toml
[aw]
manifest = 1
remove = ["gate"]          # no default gate: tool calls are denied

[[hook]]
name = "context"
replace = true             # the default context hook, with another prompt
source = "aw:context-basic@0.3"
config = { system = "Answer in one sentence." }
```

`:` is reserved in hook names for plugins. A plugin only adds: its hooks are named `<plugin>:<hook>`, so a plugin never takes the place of a default or of your own hook, and its state stays its own. You change one by its full name, such as `name = "devtools:mcp"` with `replace = true`, or drop it with `[aw] remove = ["devtools:mcp"]`.

## `[[plugin]]`

Loads an [Agent Plugin](https://github.com/agentplugins/agent-plugins-spec) (1.0.0): a directory with a `plugin.json` that bundles skills and MCP servers, and that other clients load too. aw adds its skills, its MCP servers and any aw hooks it ships, each as hooks of its own.

```toml
[[plugin]]
path = "./plugins/devtools"        # or name = "devtools", for <aw config>/plugins/devtools
permissions = { http = ["deploy.example.com:443"], process = ["./bin/validator", "npx"], env = ["DEPLOY_TOKEN"] }
hooks.lint = { permissions = { fs = [{ host = "{cwd}", mode = "ro" }] }, config = { strict = true } }
```

| Field | Meaning |
|---|---|
| `path` or `name` | The plugin's directory: a path relative to the manifest, or a directory in `plugins/` of your aw config. Exactly one ([AW0171](08-error-reference.md#aw0171)); it must exist ([AW0408](08-error-reference.md#aw0408)). |
| `permissions` | What the plugin's MCP servers may use: `http`, `schemes`, `env` and `process` only. A `process` entry starting with `./` is a program in the plugin ([AW0170](08-error-reference.md#aw0170) if it is not). |
| `hooks.<name>` | `permissions` (also `{add-dir}`, which a plugin cannot take for itself) and `config` for an aw hook the plugin ships ([AW0172](08-error-reference.md#aw0172) if it ships none of that name). A plugin's hook gets these grants and no others, and loads only when it is named here: `hooks.lint = {}` loads one that needs nothing. A hook the plugin ships that you do not name is left out with a warning ([AW0322](08-error-reference.md#aw0322)), so a plugin listed for its skills never brings a gate, an input or any other hook you did not ask for. |
| `skills`, `mcp` | `false` leaves the plugin's skills or MCP servers out. |

### What a plugin becomes

aw reads the plugin when it loads the manifest and adds one hook for each part it has, named `<plugin>:<part>`, between the defaults and the manifest's own hooks:

| Part | Hook | Component | Grants |
|---|---|---|---|
| `skills/*/SKILL.md` | `<plugin>:skills` | `aw-skills`, its context and tools only (no `allowed-tools` gate) | read-only: the plugin's `skills/` |
| `mcp.json` | `<plugin>:mcp` | `aw-mcp` | the entry's `permissions`; read-only: the plugin; read-write: its data directory |
| `extensions["dev.prettysmart.aw"].hooks` | `<plugin>:<name>` | the plugin's own `.wasm`, when the manifest names it under `hooks.<name>` | only `hooks.<name>.permissions` from the manifest |

`aw check` shows each with `(plugin <name>)`. The manifest replaces or removes a plugin's hook by its full name, as any hook below it.

- **Skills** are read as [Skills](#skills) describes, from the plugin's `skills/` directory.
- **MCP servers** follow the plugin's `mcp.json`. A stdio server's `command` is a program name or a path in the plugin starting with `./`, and it runs in the plugin's directory unless its `cwd` says otherwise. aw sets `PLUGIN_ROOT` (the plugin directory) and `PLUGIN_DATA` (its data directory) for it, and replaces `${PLUGIN_ROOT}` and `${PLUGIN_DATA}` in its `args`, `env` values and `cwd`. A remote server uses HTTPS, or HTTP to `localhost`. Each still needs its program, host or variable in the entry's `permissions`, as any MCP server does.
- **`PLUGIN_DATA`** is `<data>/plugins/<plugin>` in the aw home (moved with `--data-dir`). aw creates it when the plugin is first loaded (never for a manifest you have not approved), keeps it across updates and never deletes it; `aw cache clean` leaves it alone.

### When parts are broken

A plugin's parts fail on their own, as the specification asks:

- A `plugin.json` that breaks the 1.0.0 schema rejects the plugin, and aw does not start ([AW0323](08-error-reference.md#aw0323)): you asked for it.
- An invalid `mcp.json` leaves the MCP servers out with a warning ([AW0321](08-error-reference.md#aw0321)); an invalid server entry, an `sse` server, or one that does not start is skipped by the MCP hook with a warning in the log.
- An invalid aw hook entry leaves that hook out with a warning ([AW0322](08-error-reference.md#aw0322)).
- A skill without a description is skipped; `/skills` says why.
- Unknown `plugin.json` fields and a `hooks.json` (Agent Plugins 1.1.0, a draft aw does not run) are reported and ignored ([AW0324](08-error-reference.md#aw0324)).

### Pinning

`aw.lock` pins each plugin by a digest of every file in its directory (`.git` aside; symbolic links are recorded, not followed), and on Unix of whether each file is executable. A plugin whose files change, or where a file gains or loses its executable bit, is refused until you pin it again with `aw update` ([AW0325](08-error-reference.md#aw0325)). A lock file written before aw recorded executable bits no longer matches a plugin that ships an executable file, such as a server script: run `aw update` once to pin it again. Plugins with no executable file keep their pin. The plugin's own `.wasm` hooks are covered by that digest.

aw checks the pin when it loads the manifest, at every reload, `/reload` included, and each time it starts one of the plugin's hooks while the agent runs: at its first use, again after a failure, or because `/set` changed one of its settings. A reload that finds the plugin changed is not applied, and a hook of a changed plugin is not started; both say so ([AW0231](08-error-reference.md#aw0231)). This holds for a manifest you chose yourself too. Put the files back as they were, and the hook starts at its next use. Or pin the plugin again with `aw update`, from another terminal if aw is running: the next reload picks up the new files without a restart. Since they are new code for a hook with grants, aw asks first (`devtools:mcp: its plugin has new files (new code)`), then starts the plugin's hooks that can read files or start programs anew, and its MCP servers with them. Until then a hook that is already running keeps the servers it read before.

### Shipping aw hooks in a plugin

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

Other clients ignore the namespace and load the plugin's skills and MCP servers as usual. Only `path` sources inside the plugin are allowed. A hook's `config` may not read environment variables, and `permissions`, `limits`, `stack` and `uses` in the plugin are not applied: the user grants them in the manifest, under `hooks.<name>`, and a plugin's hook joins and calls the main stacks. A hook loads only when the manifest names it there. The permissions the component itself asks for are shown by `aw check` and `aw inspect`, as for any component.

### Security

A plugin never grants itself anything. Its MCP servers get only the entry's `permissions`, and its hooks only `hooks.<name>.permissions`. The one exception is access to its own files: its skills and MCP hooks may read the plugin's directory, and the MCP hook may write the plugin's data directory. Listing the plugin in the manifest is the consent to that. A stdio server runs natively with your rights, like any granted program.

## Reloading

aw watches the manifest it runs and its lock file. A change to either file, `/reload` in the chat, or `SIGHUP` (`kill -HUP <pid>`) queues a reload. `/reload` answers `the manifest reloads when the current driver allows, or next turn`. A reload keeps the conversation and waits until replies and tool calls in progress have finished.

By default, `aw-driver-default` lets a reload apply after a tool step, once all its tool calls have returned, before the driver asks the model again. The entire batch must affect only model, context, tools or gate hooks, leave `[aw]` settings alone and require no restart. A tool added this way can be offered to the model in the same turn. A batch with input, prompt or output hook changes or reloadable `[aw]` changes waits as a whole for the turn boundary, before the next user message starts a turn. Driver changes and changes to `[aw.paths]` or `[aw.log]` require a restart.

Between steps, a successful reload prints the usual line before the next completion, for example `↻ manifest reloaded: gh added to tools  hook edit`. When the driver offers a step boundary and the batch must wait for the turn boundary, aw prints a dim line once, for example `manifest change waits for the end of the turn: ui changed (output)`. The usual reload line appears when the batch applies. Drivers that offer no step boundary reload at the turn boundary and skip the deferral line.

To start aw with the default driver reloading only at the turn boundary, set `reload` to `"next-turn"` in its manifest entry.

```toml
[[hook]]
name = "driver"
replace = true
kind = "driver"
source = "aw:driver-default@0.3"
config = { reload = "next-turn" }
```

During a chat, use `/set driver.reload next-turn` or `/set driver.reload next-step`. The change takes effect from the next turn and lasts for the session. `queued` controls when your messages enter the conversation. You can combine either value of `queued` with either reload mode.

aw also watches each plugin's `plugin.json` and `mcp.json`; a changed plugin must be pinned again with `aw update` ([AW0231](08-error-reference.md#aw0231)), which changes the lock file and so reloads.

Hooks whose component, config, grants, limits, kinds or plugin files changed start again, new hooks start, removed hooks stop; the others keep running as they are. Every hook keeps what it remembers (a removed hook's state stays on disk), and settings you changed in the chat stay for hooks that are still there. A reload that changes the tools the model sees keeps the conversation, but with `aw-model-anthropic` the model no longer reads its reasoning from the turns before the reload: the API drops those thinking blocks, since they belong to the tools they were made with.

Each reload is compared with what runs now, hook by hook, after the defaults and `[aw] remove` are merged:

- **Narrowing or neutral** changes apply with one line, such as `↻ manifest reloaded: retry added to model`, followed by what started the reload (`changed on disk`, `/reload`, `SIGHUP` or `hook edit`): config values, removing a tools or model hook, a narrower grant, a lower limit, a new context, model or tools hook with no grants from a place already in use (the manifest's directory, or a registry repository a hook already comes from), a different order of hooks other than gates.
- **No change** to what the agent runs, such as a comment, or an edit a reload already applied, is still shown: `↻ manifest reloaded: no changes  changed on disk`.
- **Widening** changes are shown with the file's diff and asked about first, `Apply? [y/N]`: a new or wider grant, a secret reference at a new path or reading a new variable (so moving one to another host or header widens, while changing only its `format`, or removing it, does not), a higher limit, adding, replacing, removing or moving an input, prompt or output hook, adding, removing, reordering or changing a gate or its `settings` (a new gate goes above the others and could allow every call), any config change on a hook that holds a `process` grant (its config chooses what the granted program runs), new code for a hook that has grants (new files of a plugin, pinned again with `aw update`, are new code for its hooks that can read files or start programs), a registry, a repository of a registry or a directory outside the manifest's not used before, `defaults = false` or a new name in `[aw] remove`, `[aw.paths]`, `[aw.log] file` and `requires`. Only `y` followed by Enter applies the change, so a key typed ahead for the chat cannot approve it. Pressing `y` shows `yes: press Enter to apply, any other key to go back` after the question: Enter applies, pressing `y` again changes nothing, and any other key goes back to the question unanswered. At the question itself any other key, Enter alone included, declines. With stderr sent elsewhere nobody would see the question, and the change is refused as without a chat. aw draws this prompt directly, and writes any control, escape or invisible character in the changes or the diff as its escape (`\u{1b}`), so what you are asked is what is there. A prompt hook, a gate or a remembered “always” cannot approve a reload. A question between tool steps keeps your queued chat lines. Ctrl-C declines the reload and stops the turn. If you decline, the agent runs on as it was and the file stays as you or the agent left it; the next change is compared with what runs.

Without a chat (`aw run -p`, piped input) nobody can answer, so widening changes are refused ([AW0230](08-error-reference.md#aw0230)); restart aw to load them. A manifest that does not parse or resolve, a component that cannot be fetched or started, and changes to the driver, `[aw.paths]` or `[aw.log]`, which need a restart, leave the agent as it was and say why ([AW0231](08-error-reference.md#aw0231)).

### Edits from the agent

A hook granted `manifest = true` can change the manifest itself, through aw. `aw-tools-manifest` gives the model tools for it, so you can ask the agent to "add a retry middleware" or "use sonnet from now on":

```toml
[[hook]]
name = "manifest"
kind = "tools"
source = "aw:tools-manifest@0.3"
permissions = { manifest = true }
```

Setting up an agent with `aw init` or the first run asks whether to add this hook (`Let the agent add hooks and change its own setup?`, No by default) and, if you say yes, writes exactly this entry into the new manifest. `aw init` without a terminal leaves it out.

`manifest_available` lists aw's published components, which the model can add by name: for each, the `source` line that names it (a `path` to the file in a development build), the hook kinds it provides, what it does, the grants it asks for and the config keys it reads, with what each takes and its default. Adding one still asks you first whenever it needs a grant. An edit whose config the component cannot read (an unknown key, a value of the wrong type or a missing required key, at any depth, or a secret reference that is malformed, has an invalid `format` or stands where the component takes none) is refused before anything is written ([AW0146](08-error-reference.md#aw0146) to [AW0151](08-error-reference.md#aw0151)), for aw's own components before you are asked to approve it, and the model is told how to write it, so a bad edit never breaks the next message.

`manifest_reference` lists every other key a `[[hook]]` table takes, every grant `permissions` may hold and every limit, as this aw reads them, each with what it takes, its default, an example and what it does. The descriptions of `manifest_set_limits` and `manifest_set_permissions` carry the limits and an example of each grant themselves, so the model knows that `call_timeout_ms = 300000` lets a shell command run for five minutes without having to look it up.

The grant is itself widening, and it is never one of aw's defaults. Each batch of edits goes through the same comparison as a reload. A narrowing or neutral batch is written straight away. aw asks before writing a widening batch (``? Hook `manifest` asks to change the manifest. These changes widen what the agent can do:``), even when a gate allows every tool call. Once written, a batch takes effect at the next boundary that can take it. The tool tells the model when to expect it. Without a chat it is refused ([AW0230](08-error-reference.md#aw0230)) and the hook is told to ask you to make the change yourself. Either way, the reload that follows does not ask again.

- aw writes only the manifest file it runs. It keeps the file's comments and the order of its keys and hooks, and writes the file and its lock atomically. Both keep their permissions. Where one of them is a link to a file, that file is written and the link stays. For a manifest aw found itself (`./aw.toml`, or a path in `$AW_MANIFEST`) that holds only when the file is in the link's directory or below it; a link that leads anywhere else is replaced by the file. `aw add`, `aw run` and `aw update` write them the same way.
- No hook may edit its own entry, or any entry that holds `manifest`, before or after the edit ([AW0234](08-error-reference.md#aw0234)).
- If the file changed on disk since aw last read or wrote it, nothing is written ([AW0235](08-error-reference.md#aw0235)). Once the disk change reloads, ask again.
- Hooks below the file, aw's defaults, can be removed (through `[aw] remove`) but not edited. Add an entry with `replace = true` first ([AW0142](08-error-reference.md#aw0142)).
- If the reload fails when aw tries to apply it, aw puts the file and its lock back.

Before each edit, aw saves the file as it was in its state directory, under `manifest-history/`, with numbered backups. Each applied batch is logged at info with its class, changes and diff. `/manifest` shows the file and the default hooks below it. `/manifest undo` restores the file as it was before the last edit a hook made. The restore is compared like any other edit, so it asks first when it widens (restoring a hook the agent removed, say). It is refused if you have changed the file since that edit.

### Forks

With [`aw --fork`](02-chatting.md#keeping-the-agents-changes-apart), the edits above go to a fork instead of the file you run: a named manifest, `manifests/<name>-fork-<n>.toml` in the aw home, with its lock file beside it. `<name>` is the name of the manifest, or of the directory an `aw.toml` is in. The first edit makes it, from the manifest and the lock file as the session runs them:

- `[aw] forked_from` names the manifest it was made from.
- Each relative path is written out in full, so the fork works from its new place: a hook's or plugin's `path`, an `fs` grant's `host`, `[aw.paths]` and `[aw.log] file`. A grant's `host` that starts with `{cwd}` or `{home}` stays as it is. The files themselves are not copied: a fork of a project's manifest runs the components in the project, and needs them to stay there.
- A relative path in a later edit of the same session still starts in the original's directory, and is written out too.
- Secret references (`{ env = "…" }`) are copied as they are written. The file is readable by you alone.
- If aw asked you to trust the original, it keeps checking the fork the same way: it asks again when something the fork depends on, such as the project's `mcp.json`, changes in a way that widens what the agent can do.

A fork is an ordinary named manifest in every other way: `aw run <fork>` runs it and edits it in place. To rename or copy one, rename or copy both its `.toml` and its `.lock`; to delete one, delete both. A copy or a renamed fork is a manifest of your own, which aw does not ask about.

## The lock file

The lock file sits beside its manifest: `aw.toml` keeps `aw.lock`, `manifests/work.toml` keeps `manifests/work.lock`. It records the source and SHA-256 of each of the manifest's hooks the first time it loads; the default hooks are pinned by the release instead. On every later load the component must match ([AW0301](08-error-reference.md#aw0301)), and a registry component is fetched by that digest even if its tag has moved. Run `aw update` after changing a component on purpose or to move tags to what they name now. Commit the lock file with the manifest.

## Preparing a container image

`aw check` fetches every component a manifest needs by the digest in its lock file and compiles it. It starts no hook, needs no API key and never writes the lock file. Run it when you build an image, and the agent starts without reaching a registry, on the pins you reviewed. Give the agent its key only when it runs:

```dockerfile
FROM debian:stable-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl
RUN useradd --create-home agent

# The user the agent runs as: the cache is in its home and only it may use it.
USER agent
RUN curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
ENV PATH="/home/agent/.local/bin:$PATH"

RUN mkdir /home/agent/work
WORKDIR /home/agent/work
COPY --chown=agent agent.toml agent.lock ./
RUN aw check -m agent.toml

ENTRYPOINT ["aw", "run", "-m", "agent.toml"]
```

```sh
docker build -t my-agent .
docker run --rm -e ANTHROPIC_API_KEY my-agent -p "hello"
```

- **Which components the image gets.** Those the committed `agent.lock` pins: `aw check` fetches by digest, also when a tag has moved since. `aw check` passes when the lock file does not pin a hook yet, and that hook is then fetched when the agent runs. So after you change the manifest, run `aw update -m agent.toml` and commit the lock file before you build. To take what each tag names when the image is built instead, run `aw update -m agent.toml` in the build: it needs no API key either, and it changes the image's `agent.lock` when a tag has moved.
- **Compiled components fit one aw version and one CPU architecture.** Build the image on the architecture it runs on, and again after updating aw. Otherwise aw compiles the components again when it starts, still without the registry.
- **The home directory must stay.** aw keeps the cache in the [aw home](07-command-reference.md#the-aw-home) and writes sessions there. A volume mounted over it hides the cache; to put it elsewhere, set `AW_CACHE_DIR` both in the build and when the agent runs.
- **A private registry** still needs its token in `AW_REGISTRY_AUTH` while the image is built. Pass it as a build secret, so it does not stay in the image.
- **Name the manifest** with `-m`, as above. aw asks before it uses an `aw.toml` it only [found in its directory](#manifests-you-didnt-choose), and a build has nobody to answer.

[← Chatting with an agent](02-chatting.md) · [Back to contents](contents.md) · [Next: Capabilities and limits →](04-capabilities-and-limits.md)
