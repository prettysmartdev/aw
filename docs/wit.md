# WIT interfaces

Hooks and the host meet only at the WIT packages in [`wit/`](../wit). Components written with `aw-sdk` never see them; this page is for reading what crosses the boundary, or for writing a component in another language. The design rules are in [`aspec/architecture/wit.md`](../aspec/architecture/wit.md).

| Package | Where | What |
|---|---|---|
| `aw:hooks@0.1.0` | [`wit/aw-hooks`](../wit/aw-hooks) | the shared types, one interface per hook kind, and the worlds components target |
| `aw:host@0.1.0` | [`wit/aw-host`](../wit/aw-host) | what only the host can provide: `state`, `log`, `process`, `terminal` |
| WASI 0.3 | [`wit/deps`](../wit/deps) | `wasi:http`, `wasi:filesystem`, `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:sockets`, and `wasi:config/store@0.2.0-rc.1`, the one interface from before 0.3 |

## Hook interfaces

Every function is `async` and returns `result<_, hook-error>`.

| Interface | Functions |
|---|---|
| `driver` | `run()`: runs the session to completion |
| `input` | `next() -> option<message>`: the next user message, or none to end the session |
| `context` | `prepare(request) -> request` |
| `model` | `complete(request) -> stream<model-event>` |
| `tools` | `list() -> list<tool-spec>`, `call(tool-call) -> call-outcome` (`handled(tool-result)` or `not-mine`) |
| `gate` | `check(tool-call) -> decision` (`pass`, `allow(tool-call)` or `deny(reason)`) |
| `prompt` | `ask(question) -> string`: the key of the chosen answer |
| `output` | `render(stream<model-event>) -> rendered`, `show-tool(tool-activity)` |
| `lifecycle` | `notify(lifecycle-event)`: `session-start`, `turn-end`, `session-end`, `error` |

`hook-error` is `unsupported`, `invalid-input`, `backend`, `denied` or `failed`, each but the first with a message. The main types, in [`types.wit`](../wit/aw-hooks/types.wit):

- `request`: `system` prompts, `messages`, offered `tools` and provider `params`.
- `message`: a `role` (`system`, `user`, `assistant`, `tool`) and `parts`: text, tool calls, tool results, blobs and thinking.
- `model-event`: text and thinking deltas, tool calls, usage, the stop reason, or an error.
- `tool-spec`: a name, a description and a JSON Schema; `tool-call` carries JSON arguments.

## Worlds

[`worlds.wit`](../wit/aw-hooks/worlds.wit) has two worlds per kind except `driver`: `<kind>-hook` exports the kind's interface and ends its stack, `<kind>-middleware` also imports it, and the host links that import to the next hook of the stack. `driver-hook` exports `driver` and imports every other kind. All of them include `imports`: `aw:host/state`, `aw:host/log` and `wasi:config/store`.

A component may import any kind's interface but `driver` to call the head of that kind's stack, and `aw:host/terminal`, `aw:host/process` and the WASI 0.3 interfaces. A component importing anything else is refused with [AW0306](errors.md#aw0306), and a WASI 0.2 component with [AW0304](errors.md#aw0304).

## Host interfaces

| Interface | Gives |
|---|---|
| `aw:host/state` | the session's key-value store, shared by every hook and outliving any instance: `get`, `set`, `delete`, `keys(prefix)` |
| `aw:host/log` | `log(level, message, fields)` into the session log |
| `aw:host/terminal` | terminal capabilities, `read-line`, `read-key`, and writes to stdout and stderr |
| `aw:host/process` | `spawn` of a granted program, with its standard streams, `wait` and `kill` |

## Metadata

A component may carry `aw:metadata` custom sections holding JSON. `permissions` lists what it asks to be granted, in the form of a manifest grant:

```json
{"permissions": {"http": ["api.anthropic.com:443"], "fs": [{"guest": "/work", "mode": "rw"}], "process": ["git"]}}
```

Requests grant nothing; `aw inspect` shows them and `aw add` offers them.

## Versions

Adding a function, a variant case at the end or an interface is a minor version of a package; anything else is a major version, and aw keeps supporting every major version of `aw:hooks` it has shipped.
