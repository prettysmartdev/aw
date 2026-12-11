# WIT interfaces

Hooks and the host meet only at the WIT packages in [`wit/`](../wit). Components written with `aw-sdk` never see them; this page is for reading what crosses the boundary, or for writing a component in another language. The design rules are in [`aspec/architecture/wit.md`](../aspec/architecture/wit.md).

| Package | Where | What |
|---|---|---|
| `aw:hooks@0.1.0` | [`wit/aw-hooks`](../wit/aw-hooks) | the shared types and one interface per hook kind |
| `aw:host@0.1.0` | [`wit/aw-host`](../wit/aw-host) | what only the host can provide: `state`, `conversation`, `log`, `process`, `terminal` |
| `aw:worlds@0.1.0` | [`wit/aw-worlds`](../wit/aw-worlds) | the worlds components target |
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

[`worlds.wit`](../wit/aw-worlds/worlds.wit) has two worlds per kind except `driver`: `<kind>-hook` exports the kind's interface and ends its stack, `<kind>-middleware` also imports it, and the host links that import to the next hook of the stack. `driver-hook` exports `driver` and imports every other kind. All of them include `imports`: `aw:host/state`, `aw:host/conversation`, `aw:host/log` and `wasi:config/store`. The worlds are a package of their own because they name both `aw:hooks` and `aw:host`, and `aw:host` uses the `aw:hooks` types.

A component may import any kind's interface but `driver` to call the head of that kind's stack, and `aw:host/terminal`, `aw:host/process` and the WASI 0.3 interfaces. A component importing anything else is refused with [AW0306](errors.md#aw0306), and a WASI 0.2 component with [AW0304](errors.md#aw0304).

## Host interfaces

| Interface | Gives |
|---|---|
| `aw:host/state` | the calling hook's own key-value store, outliving any instance: `get`, `set`, `delete`, `keys(prefix)`. The host scopes keys to the hook's manifest name, so no hook reaches another's. |
| `aw:host/conversation` | the session's messages: `messages`, `length`, `tail(count)`, and, for the driver or a hook granted `conversation = "write"`, `append(message)` and `replace(messages)` |
| `aw:host/log` | `log(level, message, fields)` into the session log |
| `aw:host/terminal` | terminal capabilities, `read-line`, `read-key`, and writes to stdout and stderr |
| `aw:host/process` | `spawn` of a granted program, with its standard streams, `wait` and `kill` |

## Metadata

A component may carry `aw:metadata` custom sections holding JSON. `permissions` lists what it asks to be granted, in the form of a manifest grant:

```json
{"permissions": {"http": ["api.anthropic.com:443"], "fs": [{"guest": "/work", "mode": "rw"}], "process": ["git"]}}
```

`"conversation": "write"` asks to write the conversation. Requests grant nothing; `aw inspect` shows them and `aw add` offers them.

## Session files

Each session keeps its data under `sessions/<id>/` in the state directory, in formats any language reads:

- `hooks/<hook>/<key>`: one file per `aw:host/state` key, holding the bytes the hook stored. `aw-sdk` stores JSON. Hook names and keys are written with every byte other than `a-z 0-9 . _ -`, a leading `.` and the first letter of a Windows device name (`con`, `nul`, `com1` …) as `%XX`, so `plugin:gate` is `plugin%3Agate` and `Trace` is `%54race`.
- `conversation.json`: the conversation, replaced whole through a temporary file on every write, so it is never half written:

```json
{"version": 1, "messages": [
  {"role": "user", "parts": [{"type": "text", "text": "what do my notes say?"}]},
  {"role": "assistant", "parts": [
    {"type": "thinking", "text": "…", "signature": null},
    {"type": "tool-call", "id": "toolu_1", "name": "read_file", "arguments": "{\"path\":\"notes.txt\"}"}
  ]},
  {"role": "tool", "parts": [{"type": "tool-result", "call-id": "toolu_1", "content": "buy milk", "is-error": false, "status": null}]}
]}
```

`role` is `system`, `user`, `assistant` or `tool`. Each part has a `type` and the fields of that case of `aw:hooks/types.part`, named as in WIT: `text` (`text`), `tool-call` (`id`, `name`, `arguments` as JSON text), `tool-result` (`call-id`, `content`, `is-error`, `status`), `blob` (`mime`, `data` in base64) and `thinking` (`text`, `signature`). A reader refuses a `version` it does not know.

## Versions

Adding a function, a variant case at the end or an interface is a minor version of a package; anything else is a major version, and aw keeps supporting every major version of `aw:hooks` it has shipped.
