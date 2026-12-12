# Serving an agent over stdio

`aw -s` (or `aw run -s`, long form `--stdio`) serves the manifest's agent to another program over stdin and stdout, instead of to a person at a terminal. A hook granted `stdio = true` speaks the protocol; aw's `aw-openresponses` speaks [Open Responses](https://github.com/openresponses/openresponses). [`examples/openresponses.toml`](../examples/openresponses.toml) is a complete manifest:

```sh
make build guest
export ANTHROPIC_API_KEY=...
printf '%s\n' '{"type":"response.create","input":"what is here?"}' \
  | target/debug/aw -s -m examples/openresponses.toml
```

## The session

- The session runs until stdin ends, Ctrl-C or SIGTERM, and then exits with code 0. A turn still running is interrupted first, so its response ends as `response.incomplete` with `incomplete_details.reason = "interrupted"`. A second Ctrl-C exits at once.
- A failed turn does not end the session: its response fails, and the next request runs.
- stdout carries only the protocol hook's lines, one JSON value per line. Nothing else writes it: other hooks' terminal writes go to stderr.
- stderr carries aw's own errors, warnings and notices as JSON lines, one log record each: `{"time", "level", "hook": "aw", "message", "fields"}`, where an error's `fields` hold its `code`, `help`, `location` and `causes`.
- There is no chat: no line editor, status lines, spinner, colour or terminal title. A reload or manifest edit that widens the agent is refused ([AW0230](errors.md#aw0230)), and gate questions go to the prompt stack.
- `-s` with `-p` is a usage error ([AW0500](errors.md#aw0500)). For one request, send one line and close stdin.

A hook uses `aw:host/stdio` only with `permissions = { stdio = true }` ([AW0240](errors.md#aw0240)) and only in `aw -s` ([AW0241](errors.md#aw0241)). See [capabilities.md](capabilities.md#grants).

## Open Responses (`aw-openresponses`)

```toml
[aw]
manifest = 1
remove = ["input", "ui"]

[[hook]]
name = "openresponses"
source = "aw:openresponses@0.1"
permissions = { stdio = true, conversation = "write" }
```

The hook is the session's input, context, output and prompt, as one instance; it replaces the default `input` and `ui` hooks. Its messages follow the WebSocket transport of Open Responses, one JSON object per line: the client sends `response.create`, aw answers with the streaming events of one response, and runs one response at a time, in order. `conversation = "write"` is needed only for a first request that carries earlier messages (see below).

### Requests

A line `{"type": "response.create", …}` holds the fields of `CreateResponse` that aw supports:

| Field | aw |
|---|---|
| `input` | A string, or `message` items with `role` `user` or `assistant` and `content` of `input_text`, `output_text` or `input_image` parts. Images are base64 data URLs (`data:image/png;base64,…`). The last item is the new user message. |
| `previous_response_id` | Optional. When given, it must be the id of the last response that completed or was incomplete; otherwise the line is answered with `previous_response_not_found` (status 404). A failed response cannot be continued. |
| `instructions` | Added to the system prompt for this response only. |
| `metadata` | Echoed in the response. |
| `store` | Echoed; aw keeps the session as the manifest says either way. |
| `model` | Accepted when it is the model that served the previous response (or before the first); the manifest chooses the model. |
| `tool_choice` | `auto` only. |
| `tools` | Empty only: aw runs its own tools. |

Every other field, when not `null`, is answered with an error naming it (`unsupported_parameter`): `stream`, `stream_options` and `background` (every response streams), `max_output_tokens` (set the model's limit in the manifest), sampling parameters, `conversation`, `function_call_output` items and client tools. Earlier items may seed the session only in its first request, when the conversation is empty; later requests send only the new message.

A line that is not JSON, not UTF-8, longer than 16 MiB or not a request aw supports is answered with the transport's error envelope, and the next line is read:

```json
{"type":"error","status":400,"error":{"type":"invalid_request_error","code":"unsupported_parameter","message":"aw runs its own tools; client tools are not supported","param":"tools"}}
```

### Responses

Each request is answered with `response.created` and `response.in_progress`, then the response's items as they stream, then one of:

- `response.completed`;
- `response.incomplete`, `incomplete_details.reason` `max_output_tokens` (the model hit its limit) or `interrupted` (Ctrl-C or SIGTERM);
- `response.failed`, with `error.code` the kind of failure: `unavailable` (rate limited, overloaded or unreachable), `server_error`, `invalid_input`, `denied`, `unsupported` or `hook_failed`. aw's own `AW` code and fix are in the stderr log.

The model's text is a `message` item (`response.output_item.added`, `response.content_part.added`, `response.output_text.delta`, … `response.output_item.done`), its reasoning a `reasoning` item with `response.reasoning.delta` events. `usage` adds up every model call of the turn: `input_tokens` includes cached tokens, also given as `input_tokens_details.cached_tokens`, and `output_tokens_details.reasoning_tokens` counts reasoning. `model` is the model that served the turn. `sequence_number` counts every event of the session.

### aw's extensions

aw's tools run inside aw, so they are not `function_call` items, which the client would run. They are items of aw's own types, in `output` like any other:

| Item | Fields |
|---|---|
| `aw:tool_call` | `id`, `status`, `call_id`, `name`, `arguments` (JSON text) |
| `aw:tool_result` | `id`, `status` (`completed`, or `refused` when a gate or the model's tool list refused the call), `call_id`, `output`, `is_error`, `duration_ms` |

A question from a gate or another hook is an `aw:approval_request` event: `id`, `response_id`, `text`, `choices` (`key` and `label`), `default` and `source`. `approvals` in the hook's config says who answers:

- `"deny"` (default): aw answers with the choice that declines (keyed `n`, `no` or `deny`, or labelled no or deny) and adds `"auto_denied": true` and the `choice` to the event. A question with no such choice fails the call that asked it.
- `"client"`: the client answers with `{"type": "aw:approval_response", "id": "appr_1", "choice": "y"}`. Lines that come before the answer wait and run after it. Changing `approvals` widens the agent, since it hands the client the approval of tool calls.

| `config` | Default |
|---|---|
| `approvals`: who answers questions, `"deny"` or `"client"` | `"deny"` |

### Session ids

Response ids are `resp_<session>_<n>`, item ids `msg_…`, `rs_…`, `aw_tc_…` and `aw_tr_…`, and approval ids `appr_<n>`. The hook keeps its id counter and the last response id in its state for the session.
