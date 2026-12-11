# WIT interfaces

Hooks and the host meet only at the WIT packages in [`wit/`](../wit). Components written with `aw-sdk` never see them; this page is for reading what crosses the boundary, or for writing a component in another language. The design rules are in [`aspec/architecture/wit.md`](../aspec/architecture/wit.md).

| Package | Where | What |
|---|---|---|
| `aw:hooks@0.1.0` | [`wit/aw-hooks`](../wit/aw-hooks) | the shared types and one interface per hook kind |
| `aw:host@0.1.0` | [`wit/aw-host`](../wit/aw-host) | what only the host can provide: `state`, `conversation`, `log`, `process`, `terminal` |
| `aw:worlds@0.1.0` | [`wit/aw-worlds`](../wit/aw-worlds) | the worlds components target |
| WASI 0.3 | [`wit/deps`](../wit/deps) | `wasi:http`, `wasi:filesystem`, `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:sockets`, and `wasi:config/store@0.2.0-rc.1`, the one interface from before 0.3 |

## Hook interfaces

Every function is `async`. Each returns `result<_, hook-error>` except `model.complete`, whose failures arrive in its stream.

| Interface | Functions |
|---|---|
| `driver` | `run()`: runs the session to completion |
| `input` | `next() -> option<message>`: the next user message, or none to end the session |
| `context` | `prepare(request) -> request` |
| `model` | `complete(request) -> stream<model-event>`: every failure, also one before anything streamed, is the stream's `error` event |
| `tools` | `list() -> list<tool-spec>`, `call(tool-call) -> tool-result`; a call no hook of the stack has fails at its end with `invalid-input` |
| `gate` | `check(check-request) -> decision` (`allow(tool-call)` or `deny(reason)`); a middleware with no opinion returns what the gates below decide, and the end of the stack denies |
| `prompt` | `ask(question) -> string`: the key of the chosen answer |
| `output` | `render(stream<model-event>)`: shows a completion while the driver assembles the message from the same events; a stream that ends without `stop` or `error` was interrupted. `notify(event)`: `session-start`, `session-end`, `turn-start`, `turn-end`, `tool(tool-activity)`, `error(hook-error)` for a failure that ended a turn, and `custom`. Output only observes, and the end of the stack shows nothing. |

`hook-error` is `unsupported`, `invalid-input`, `backend`, `denied`, `failed` or `unavailable`, each but the first with a message. The main types, in [`types.wit`](../wit/aw-hooks/types.wit):

- `request`: `system` prompts, `messages`, offered `tools`, provider `params` and `meta`.
- `message`: a `role` (`user`, `assistant`, `tool`) and `parts`: text, tool calls, tool results, blobs, thinking, redacted thinking and `custom`. System prompts are only in `request.system`.
- `tool-result`: the `call-id`, `content` as a list of `result-part`s (text, blobs, `custom`), `is-error`, a `status` for the user, and `ext`.
- `model-event`: text and thinking deltas, a thinking signature, redacted thinking, tool calls, `custom` data, usage (with `reasoning-tokens` and `ext`), the stop reason (`end-turn`, `tool-use`, `max-tokens`, `refusal` or `other(name)`), or an error.
- `tool-spec`: a name, a description, a JSON Schema and `ext`; `tool-call` carries JSON arguments.
- `check-request`: the `call`, the `spec` of the tool called, the call's `origin` when not the model, and `ext`.
- `question`: the `text`, `choices`, `default-key`, the `source` that asks, and `ext`.
- `ext`: a list of `(key, value)` pairs, the key namespaced (`mcp.annotations`, `anthropic.cache`) and the value JSON. `custom` is a namespaced `type` with JSON `data`. Both carry data the other types have no field for, so it needs no new version.

## Worlds

[`worlds.wit`](../wit/aw-worlds/worlds.wit) has one world, `hook`, with everything a hook may import: the WASI 0.3 CLI imports, `wasi:http/client`, `wasi:config/store`, every `aw:host` interface and every hook kind but `driver`. Each kind has a world of its own that includes `hook` and exports the kind: `world gate { include hook; export aw:hooks/gate@0.1.0; }`. A component only imports what it uses, and the host grants nothing a manifest does not. A middleware imports its own kind, and the host links that import to the next hook of the stack. The worlds are a package of their own because they name both `aw:hooks` and `aw:host`, and `aw:host` uses the `aw:hooks` types.

A component may export several kinds, such as `output` and `prompt`. A manifest entry joins every stack its component exports, as one instance, unless its `kind` narrows it.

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
  {"role": "tool", "parts": [{"type": "tool-result", "call-id": "toolu_1", "content": [{"type": "text", "text": "buy milk"}], "is-error": false, "status": null}]}
]}
```

`role` is `user`, `assistant` or `tool`. Each part has a `type` and the fields of that case of `aw:hooks/types.part`, named as in WIT: `text` (`text`), `tool-call` (`id`, `name`, `arguments` as JSON text), `tool-result` (`call-id`, `content`, `is-error`, `status`, and `ext` when not empty), `blob` (`mime`, `data` in base64), `thinking` (`text`, `signature`), `redacted-thinking` (`data`) and `custom` (`custom-type`, `data` as JSON text). A tool result's `content` is a list of parts of type `text`, `blob` or `custom`; `ext` is a list of `[key, value]` pairs. A reader refuses a `version` it does not know.

## Versions

While aw is 0.x, every change to a WIT package is a new version of it, and the host keeps an adapter for each version it has shipped, so components built against an older one keep loading. Data that adds to what crosses the boundary without changing its meaning goes in an `ext` list or a `custom` value instead, and needs no new version.
