# Capabilities and limits

Every hook runs in its own sandbox and gets exactly what its manifest entry grants, nothing more. This page lists what a component has without any grant, every grant, and the limits that always apply. The rules behind them are in [`aspec/architecture/security.md`](../aspec/architecture/security.md).

aw enforces every grant itself: no component reads its grants or is trusted to keep to them, so no component can reach more by skipping a check. In the same way, aw sends every tool call through the gates before any tool runs, whichever hook makes it; see [Tool calls and gates](01-concepts.md#tool-calls-and-gates).

## Without grants

| Interface | What a component gets |
|---|---|
| its kind's `aw:hooks` interface | calls from the hook above it, and, for middleware, the hook below it |
| other kinds' `aw:hooks` interfaces | calls to the head of that kind's stack, or the stack `uses` names |
| `aw:host/state` | the hook's own key-value store for the session: keys of 1 to 128 characters, values up to 16 MiB. No hook sees another's keys. |
| `aw:host/conversation` | reading the conversation; the driver also writes it |
| `aw:host/log` | records in the session log, tagged with the hook's name |
| `aw:host/terminal` | the terminal's size and colour capability, whether the user chats, whether the session is live (a chat or `aw -s`), and Ctrl-C; reading lines or keys and writing need the `terminal` grant, suggesting the next message the `suggest` grant |
| `aw:host/commands` | the list of the session's slash commands; running one needs the `terminal` grant |
| `wasi:config/store` | the hook's own `config` values, with secrets resolved |
| `wasi:clocks`, `wasi:random` | time and randomness |
| `wasi:cli` | only the variables its `env` grant names; no standard input or output |
| `wasi:filesystem` | no directories |
| `wasi:http` | every request denied |
| `wasi:sockets` | no TCP, UDP or name lookups |
| `aw:host/process` | every program denied |
| `aw:host/status` | no status lines |
| `aw:host/manifest` | nothing: reading or changing the agent's manifest needs the `manifest` grant |
| `aw:host/stdio` | nothing: reading stdin and writing stdout in `aw -s` needs the `stdio` grant |

## Grants

| Grant | Form | Allows |
|---|---|---|
| `fs` | `[{ host = "<dir>", mode = "ro" }]` | the host directory, seen at its own path with symbolic links resolved, or at the absolute path in the optional `guest`; `mode` is `ro` (default) or `rw`. `{cwd}` in `host` is the directory aw was started in, and `{add-dir}` every directory given with `--add-dir`, which no other grant gives a hook ([`fs` grants](03-manifests.md#permissions-and-limits)). Symbolic links inside it lead only to places inside it, as relative links: a link out of it, or an absolute link, is refused. |
| `http` | `["host:port"]`, or a pattern: `["*.example.com:443"]`, `["*:443"]`, `["example.com:*"]` | outgoing HTTP requests to that host and port. `*.example.com` is any subdomain of `example.com`, not `example.com` itself; `*` is any host; a port `*` is any port. `*` stands only for the whole leftmost label or the whole host, and `*:*` is refused ([AW0180](08-error-reference.md#aw0180)). A pattern never matches an IP address or `localhost`. Each request, including a redirect, is checked. |
| `schemes` | `["http"]` | plain-HTTP requests, to the hosts `http` grants. `http` is the only scheme to grant: every hook has `https`, a `file:` URL reaches only the directories `fs` grants, and decoding a `data:` URL needs no grant. Any other entry is refused ([AW0181](08-error-reference.md#aw0181)). |
| `env` | `["NAME"]` | the named environment variables, also for the programs the hook starts. |
| `conversation` | `"write"` | appending to and replacing the conversation, as compaction does. The driver writes it without the grant. |
| `terminal` | `true` | reading the user's lines and keys, writing to the terminal, showing live lines, and running slash commands for the user. The default `input` and `ui` hooks have it; a hook that replaces one needs it in its own entry. Written text keeps colours and styling, carriage returns and erase-line; every other control character and escape sequence is removed. Live lines (`set-live`), such as a running tool's latest output, are drawn under the cursor's line in a slot of the hook's own, at most 20, each wrapped to the terminal's width and keeping only colours and styling; aw removes them at the end of every turn and when the hook's instance ends, and draws none outside a chat or when stderr is not a terminal. |
| `suggest` | `true` | suggesting the user's next message with `aw:host/terminal.suggest`. The next input line shows it dim, marked `⇥ tab`; it becomes input only when the user takes it with Tab and sends it with Enter, and typing anything else drops it. aw keeps plain text only, the first line, at most 200 characters, and ignores it in a one-shot run. It is separate from `terminal`: a hook may suggest without reading or writing the terminal. |
| `status` | `1` to `8` | up to that many status lines kept on screen under the input and the spinner, in a slot of the hook's own, drawn in manifest order. Control characters are removed and lines are cut to the terminal width. |
| `process` | `["git", "/usr/bin/env"]` | starting exactly these programs: a name found on aw's `PATH`, or an absolute path. Arguments are passed as they are, with no shell. A program sees only the `env` grant's variables and those the hook sets, which may not be ones that make it load or run other code, such as `PATH`, `LD_*`, `BASH_ENV`, `NODE_OPTIONS`, `PYTHONPATH` or `GIT_SSH_COMMAND`; runs in a granted directory (the first one the hook is granted unless it names another; a hook with no `fs` grant cannot start one without naming a directory), and is killed when waiting for it takes longer than `call_timeout_ms` or the hook ends. It runs in a process group of its own: suspending aw with Ctrl-Z does not suspend it, and one that prompts on `/dev/tty`, as `sudo` and `ssh` do for a password, may be stopped until that timeout kills it. |
| `stdio` | `true` | in stdio mode (`aw -s`), reading stdin and writing stdout one line at a time through `aw:host/stdio`, to speak a protocol such as Open Responses with another program; see [Serving an agent over stdio](02-chatting.md#serving-an-agent-over-stdio). Only hooks with the grant write stdout. Lines are data: aw checks only that each is UTF-8, has no line break and is at most 16 MiB. Outside `aw -s` the calls fail. |
| `manifest` | `true` | reading the manifest file aw runs and changing it one edit at a time through `aw:host/manifest`. Every edit is compared with what runs and asked about when it widens, exactly like a reload, and no hook may edit its own entry or one that holds `manifest`; see [Edits from the agent](03-manifests.md#edits-from-the-agent). The grant is itself widening. |

Components built with `aw-sdk` can say which permissions they need. That grants nothing: `aw check` shows each request the manifest leaves ungranted, `aw inspect` lists them and `aw add` asks before granting each one (`--yes` grants them all).

A request to a host that is not granted fails inside the component and aw shows [AW0213](08-error-reference.md#aw0213); the session continues. Starting a program that is not granted fails the same way with [AW0216](08-error-reference.md#aw0216): `git` grants `git` only, not `/usr/bin/git`, `./git` or `sh -c git`. Writing the conversation without the grant fails the same way with [AW0220](08-error-reference.md#aw0220), showing status lines without the grant, or more than granted, with [AW0222](08-error-reference.md#aw0222), none of those lines being shown, and reading or writing the terminal, or showing live lines, without the grant with [AW0223](08-error-reference.md#aw0223), shown once per instance, as is suggesting a message without the `suggest` grant ([AW0237](08-error-reference.md#aw0237)). Calling `aw:host/manifest` without the grant fails with [AW0233](08-error-reference.md#aw0233). Calling `aw:host/stdio` without the grant fails with [AW0240](08-error-reference.md#aw0240), and outside `aw -s` with [AW0241](08-error-reference.md#aw0241), each shown once per instance. Starting a program without naming a directory, with no `fs` grant, fails with [AW0224](08-error-reference.md#aw0224). Without an `fs` grant a component sees no files, and without an `env` grant no variables. A plain-HTTP request without `schemes = ["http"]` fails the same way with [AW0271](08-error-reference.md#aw0271).

aw resolves each request's host name itself and checks every address it resolves to before connecting. An address that is not public (loopback, private, shared, link-local, where cloud metadata services live, multicast, unspecified, and the IPv4-mapped, IPv4-compatible, NAT64 and 6to4 forms of these) is refused with [AW0270](08-error-reference.md#aw0270) unless a grant names that host exactly, as `localhost:11434` or `10.0.0.5:8080` do; a pattern never reaches one. aw then connects to an address it checked, without resolving again, so a name cannot be re-pointed after the check. Starting a program that is not granted fails the same way with [AW0216](08-error-reference.md#aw0216): `git` grants `git` only, not `/usr/bin/git`, `./git` or `sh -c git`. Writing the conversation without the grant fails the same way with [AW0220](08-error-reference.md#aw0220), showing status lines without the grant, or more than granted, with [AW0222](08-error-reference.md#aw0222), none of those lines being shown, and reading or writing the terminal, or showing live lines, without the grant with [AW0223](08-error-reference.md#aw0223), shown once per instance. Calling `aw:host/manifest` without the grant fails with [AW0233](08-error-reference.md#aw0233). Starting a program without naming a directory, with no `fs` grant, fails with [AW0224](08-error-reference.md#aw0224). Without an `fs` grant a component sees no files, and without an `env` grant no variables.

A granted program runs natively, outside the sandbox, with your rights: grant only programs you would run yourself, and keep a gate in front of tools that start them.

An `fs` grant confines the component, not the programs it starts: a granted program follows symbolic links and reaches any file you can. No grant lets a component follow a link out of a granted directory, since following one would grant the directory it points to; to let a hook reach that directory, grant it too.

### Approvals and the sandbox

A gate decides whether a tool call runs; grants decide what it can reach. They are separate, and `--approval allow-all` ([Approval modes](02-chatting.md#approval-modes)) removes only the question:

- Every tool still runs in its sandbox with exactly its grants. No approval mode adds a grant.
- aw still sends every call through the gates, so another gate in the stack can still refuse it.
- A reload or a manifest edit that widens a grant is still asked about by aw itself, and refused without a chat.

What a grant allows then happens without anyone looking: a tool with `mode = "rw"` can overwrite files, and a granted program runs outside the sandbox with your rights. Before a run with `allow-all`, grant only what the run needs, or run aw in a container.

### Project instructions

An agent set up with file access sends the `AGENTS.md` of the directory it starts in to the model ([Prompts from files](03-manifests.md#prompts-from-files)). The file comes from the repository, so treat it like any file the agent reads: untrusted input that can ask the model for anything. It cannot change a grant or approve a call: every tool call it leads to still goes through the gates and runs with exactly its hook's grants. The hook that reads it holds one read-only grant and nothing else. To stop reading it, remove the `project` hook from the manifest.

## Secrets

A component never reads aw's environment: without an `env` grant it sees no variables. The one other way a variable reaches a hook is a secret reference in its `config`, `{ env = "NAME" }` or `{ env = "NAME", format = "Bearer {}" }` ([Secrets](03-manifests.md#secrets)), and it is bounded on every side:

- **It reads one variable.** A reference is a table of exactly `env` and optionally `format`. `format` is literal text with exactly one `{}`, no control characters and at most 256 bytes; it can hold no other reference. At a secret position, a malformed reference is refused ([AW0149](08-error-reference.md#aw0149)), never passed on as text.
- **It goes to one place.** aw reads the variable, puts it into `format`, and passes the final text, through `wasi:config`, to the hook whose config holds the reference, at that one position. The hook never sees the variable's name or the `format`, and aw never puts the value in the hook's environment, the lock file, logs or error messages.
- **Only where the component takes one.** The component declares the positions that take a secret, such as `api_key`, every header value of `aw-tools-fetch` (`headers.*.*`) or anywhere in a server of `aw-mcp` (`mcpServers.*.**`); `aw inspect` lists them. A reference anywhere else, at any depth, is refused before the hook starts ([AW0150](08-error-reference.md#aw0150)), so a manifest cannot route a secret into a value the component logs, shows the model or sends elsewhere. A component with no `config` declaration takes references anywhere, as it says nothing about where they go.
- **New destinations are asked about.** A reference at a new path, such as the same variable moved to another host's headers, or one reading a new variable, widens the agent: a reload or an edit from the agent asks you first, as a new grant does ([Reloading](03-manifests.md#reloading)). Changing only `format`, or removing a reference, does not.
- **Never from a flag or the chat.** A setting's value is always literal: a value with an `env` key at any depth, `format` tables included, is refused ([AW0139](08-error-reference.md#aw0139)), and a key that takes secrets is never a setting.
- **Plugins cannot read one.** A hook whose config in a plugin's own `plugin.json` holds a reference is left out with a warning ([AW0322](08-error-reference.md#aw0322)); only your manifest's `hooks.<name>.config` can give a plugin's hook a secret.

What the hook does with the value is then up to the hook, such as passing it to a program it starts: a component given a secret is trusted with it, as with any grant.

## Limits

| Limit | Default | Range |
|---|---|---|
| `memory_mb` | 256 | 1–4096 |
| `call_timeout_ms` | 30000 | 1–3600000 |

`memory_mb` caps the component's linear memories and tables together. `call_timeout_ms` caps the time the component itself computes during one call; time spent waiting on other hooks, the network or the user does not count. Calls into one component can overlap, and each is charged with everything the component computes while it runs, so other calls never give a long one more time. A hook that breaks a limit fails that call ([AW0202](08-error-reference.md#aw0202), [AW0203](08-error-reference.md#aw0203)) and the next call gets a fresh instance; the session continues unless the hook was the driver. It also bounds waiting for a program the hook started, which is then killed with the programs it started in turn. A hook can read that bound from the program it started (`time-limit` in `aw:host/process`) and report it with the call's progress, as `aw-tools-shell` does; in a chat the tool line then shows how long is left during the last fifth of it, such as `4m 05s · 55s left` (see [Live tool output](02-chatting.md#live-tool-output)).

What a hook passes to aw or to another hook is copied out of its memory into aw's, where `memory_mb` does not count it. So aw also bounds what it holds for one instance of a hook, with no setting other than `memory_mb`:

| What | Bound | Past it |
|---|---|---|
| One call, one result or one write to a stream | the hook's `memory_mb`, at least 32 MiB and at most 128 MiB | the hook is stopped as for a trap ([AW0242](08-error-reference.md#aw0242)) |
| Handles held at once: files, HTTP requests, sets of headers, bodies, child processes, streams, futures, calls in flight | 4096 | the hook is stopped as for a trap ([AW0243](08-error-reference.md#aw0243)) |
| One set of HTTP headers the hook builds | 32 KiB, names, values and bookkeeping together | the header is refused (`size-exceeded`) |
| Calls to other hooks in flight | 256, with arguments of twice one call's bound together | the call fails at once with `failed`; it is not queued |
| One model event passed between hooks | 4 MiB | the reader gets an `error` event and the stream ends |
| Model events waiting to be read by other hooks | 128 MiB | as above |
| `read-line` calls waiting for the user | 32, each with 16 KiB of prompt | the call fails with `io`; a longer prompt is cut |
| A live line, a status line | 4 KiB, 1 KiB of text | cut, marked with `…` |

A hook that stays within its memory cap and closes what it opens does not meet these. State, the log and tool progress have bounds of their own (see [Writing hooks](05-writing-hooks.md)).

## Fetching

A component from a registry is checked before it is cached or compiled: its bytes must hash to the digest it was fetched by. A download is at most 256 MiB; a component the registry declares larger is refused before it is fetched ([AW0317](08-error-reference.md#aw0317)). aw tries a download up to three times, resuming from the bytes it already has.

Private components need a token for their registry in `AW_REGISTRY_AUTH`, as comma-separated `<registry>=<token>` or `<registry>=<user>:<token>` entries, for example `ghcr.io=ghp_…` (a GitHub token with `read:packages`). Each token goes only to its own registry and the token service it names, over HTTPS unless that service is itself on the loopback interface. aw talks plain HTTP only to hosts on `localhost`, `127.0.0.1` or `[::1]`, and refuses a redirect to any other host over plain HTTP.

[← Manifests](03-manifests.md) · [Back to contents](contents.md) · [Next: Writing hooks →](05-writing-hooks.md)
