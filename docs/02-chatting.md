# Chatting with an agent

`aw` (or `aw run`) in a terminal starts a chat with the manifest's agent. With aw's [default hooks](03-manifests.md#default-hooks), a manifest needs only a model and the tools it offers; [`examples/aw.toml`](../examples/aw.toml) is a coding assistant with Claude and file tools:

```sh
make build guest
export ANTHROPIC_API_KEY=...
target/debug/aw -m examples/aw.toml
```

The first run compiles each component, one spinner line per component, then a single `Ready` line. Later runs use the compiled cache and print nothing before the prompt.

## Typing

| Key | Does |
|---|---|
| Enter | Sends the message. |
| Alt-Enter, Ctrl-J | Starts a new line in the message. Pasted text stays one message. |
| Up, Down | Moves through earlier messages. History is kept per manifest in the aw home. |
| Tab | Completes slash commands and file paths. On an empty line showing a suggestion, takes it. |
| Ctrl-C | Clears the line; on an empty line, shows `Press Ctrl-C again to exit`, and a second Ctrl-C within two seconds exits. |
| Ctrl-D | Exits. |

### Suggestions

The input line can show a suggested next message, dim, with `⇥ tab` after it. Tab puts it into the line, where you can edit it or send it with Enter; typing anything else drops it. A suggestion is never sent on its own. The very first run, right after setup, suggests `add a model and usage status line`, which, with the manifest tools setup adds, asks the agent to set up the [status line](#the-status-line). After that, only a hook granted `suggest = true` can suggest a message (see [Capabilities](04-capabilities-and-limits.md#grants)), and only for the next line.

Slash commands are never sent to the model. The input hook answers its own and sends the rest to the session's command registry, which routes each to whoever offers it. With the default hooks you have:

| Command | Comes from | Does |
|---|---|---|
| `/help` | the input hook | Lists every command, with its arguments and where it comes from. |
| `/quit` | the input hook | Ends the chat. |
| `/set [<hook>.<key> [<value>]]` | aw | Alone, lists the settings that may change now, their values and where each comes from. With a setting, changes it from the next turn; without a value, offers its values. |
| `/reload` | aw | Reloads the manifest before your next message; see [Reloading](03-manifests.md#reloading). |
| `/model [<id>]` | the model hook | Changes the model from the next turn. Alone, lists the models the provider offers, the current one marked, to pick with the arrow keys and Enter. |
| `/effort [<level>]` | the model hook | Changes how much the model thinks, from the next turn. |
| `/compact` | `aw-context-compact`, when you add it | Summarises older turns now. |
| `/skills [off [name]]` | `aw-skills`, when you add it | Alone, lists the skills, the active ones marked `●`, and any problems with them. `off` unloads every active skill, `off <name>` one. |
| `/<skill> [request]` | `aw-skills`, when you add it | Loads the skill and sends the request, or `Use the <skill> skill.` without one. See [Skills](03-manifests.md#skills). |
| `/manifest [undo]` | `aw-tools-manifest`, which setup offers to add | Alone, shows the manifest file and the default hooks below it. `undo` restores the file as it was before the last edit the agent made, asking first when that widens; see [Edits from the agent](03-manifests.md#edits-from-the-agent). |
| `/usage`, `/show-usage` | `aw-status-usage`, when you add it | Shows the session's usage; switches the usage on the status line on or off (see [The status line](#the-status-line)). |

Other hooks add their own: a setting a component lets change during a session gets a command, and the command of an on-or-off setting typed alone switches it on, and typed again, off; and a component can offer commands of its own (see [Writing a hook](05-writing-hooks.md#settings-and-slash-commands)). `/help` lists what your manifest has. A change takes effect when the turn ends: the hook starts again with its new settings, keeping the conversation and what it remembers. If it cannot start again, it keeps running as it was and you are told why ([AW0227](08-error-reference.md#aw0227)).

```
› /model claude-sonnet-5-5
anthropic.model is now claude-sonnet-5-5, from the next turn
› /set anthropic.effort huge
error[AW0138]: setting `anthropic.effort` cannot be `huge`: it takes one of low, medium, high, xhigh, max
```

Values are typed as they are, never `{ env = "NAME" }`: a setting changed in the chat or by a flag never reads the environment ([AW0139](08-error-reference.md#aw0139)). Changes last for the session and are not written to the manifest. When two hooks offer a command of the same name, type it with the hook's name, such as `/compact:compact` for the `compact` hook's `/compact`.

Any other `/word` is answered with `unknown command /word; /help lists the commands`. A line that only starts with `/`, such as `/etc/hosts: what is it?`, is a message. Tab completes every command in the registry. History keeps the last 1000 messages.

## What you see

```
› what do my notes say?
⠋ thinking 2s
Let me look.
? Allow read_file?
    path = "notes.txt"
  [y] yes  [n] no  [a] always this session yes
✓ read_file path = "notes.txt"  0.1s
The notes say **buy milk**.
```

- A dim spinner shows while the model has not answered yet.
- Answers stream as they arrive, with light Markdown: headings and **bold** emphasised, `code` highlighted, code blocks set off with a dim rule.
- Thinking is hidden and summarised as `thought for 6s`; set `show_thinking = true` in the output hook's config to see it dim.
- After approval, a tool call shows its name and argument summary with a spinner while running; a call finishing within 80 ms goes straight to its final line. `✓` marks success; `✗` marks failure, refusal or interruption. A failure can show up to three nonblank detail lines; a refusal shows its reason. A result's status precedes its duration, as in `✗ shell cargo test  exit 101 · 4.2s`. Duration excludes approval time. MCP names include the server. Live lines wrap above the input row, hide during questions and update independently for concurrent calls.
- Without Unicode, the spinner and marks use ASCII (`|`, `+`, `x`); `NO_COLOR` removes colour while retaining the marks. In one-shot runs or without a terminal, tool activity is plain stderr: `shell cargo test: started`, then `shell cargo test: ok (1.3s)` or `failed (...)` / `interrupted (...)`. A refusal has only a `refused: reason` line.
- An error during a turn, such as the provider rejecting the key, is shown in place and the prompt returns.
- Hooks granted `status` lines keep them under the input while you type and under the spinner, the answer and the input line during a turn, such as usage and cost after each turn. They are not part of the scrollback and go away when the chat ends.

## Typing while the agent works

The input line stays open while the agent works. You can write your next message, and send it, without waiting for the turn to end:

```
⠼ shell cargo test
queued · also check the docs build
queued · /quit  end the chat
› and then commit█
anthropic · claude-fable-5-2
```

- The line sits under the answer and the tool lines, and above the status lines. You edit it with the usual keys: Left, Right, Home, End, Backspace, Delete, Ctrl-A, Ctrl-E and Ctrl-U; Alt-Enter or Ctrl-J starts a new line; pasted text goes in as typed. History, Tab completion and suggestions are only at the prompt between turns.
- Enter **queues** the message. It shows dim above the line as `queued · …`, in the order you sent it. A queued slash command shows what it does after it, as `/help` would describe it.
- You can't edit or remove a message once it is queued. To take queued messages back, press Ctrl-C (see [Stopping](#stopping)).
- When a gate asks to approve a tool call, the line and the queue are hidden and your keys answer the question; the line comes back as you left it.

When a queued message goes to the agent, it leaves the queue and shows in the conversation as if you had just sent it (`› also check the docs build`). When that happens is up to the [driver](01-concepts.md). The default driver has two ways, set with `queued` in its config:

| `queued` | Your queued messages go |
|---|---|
| `"between-steps"` (default) | into the running turn: after the agent's next tool calls finish, before it asks the model again, so the model sees them as soon as it can. If the model answers without calling a tool, the turn ends and the queue starts the next turn. |
| `"next-turn"` | each as a turn of its own, in order, once the current turn ends. |

```toml
[[hook]]
name = "driver"
replace = true
kind = "driver"
source = "aw:driver-default@0.1"
config = { queued = "next-turn" }
```

The driver's config is set for the session: there is no command to change `queued` while you chat. Another driver may take queued messages differently; one that doesn't take them mid-turn runs each as its own turn.

Slash commands always wait for the turn to end, and so does everything you queued after one: a command runs between turns, as if you had typed it at the prompt, so `/model` or `/set` never change anything halfway through a turn. Any queued line that starts with `/` waits, even one that is a message, such as `/etc/hosts: what is it?`. `/quit` sent during a turn ends the chat once the turn ends. **Anything you queued after `/quit` is never sent, and is lost when the chat ends.**

## Your terminal's tab and title

In Windows Terminal, Ghostty, kitty, WezTerm, VS Code, iTerm2 and VTE terminals (GNOME Terminal, Tilix), aw shows what it is doing in the tab or taskbar while you chat: busy while it works, paused while it waits for you to answer, an error when a turn failed, and nothing when it waits for your next message. Where the terminal keeps a stack of titles, the window title reads `aw · working`, `aw · needs you`, `aw · error` or `aw`, and goes back to what it was when aw exits.

Turn it off, on for a terminal aw does not recognise, or change the title in the manifest:

```toml
[aw.terminal]
osc = "off"                       # "auto" (default), "on" or "off"
title = "{manifest} · {state}"    # "" leaves the title alone
```

Nothing is sent with `-p`, piped input or output on stderr that is not a terminal. See [Manifests](03-manifests.md#awterminal).

## The status line

`aw-status-usage` keeps one line under the input from the first answer on. It is not one of the default hooks; add it to your manifest (or ask the agent to, with the manifest tools) with one status line:

```toml
[[hook]]
name = "usage"
kind = "output"
source = "aw:status-usage@0.1"
permissions = { status = 1 }
```

The line names the provider and model of the latest answer. The usage after them is off until you turn it on, with `config = { show_usage = true }` or, for the session, `/show-usage`, which switches it on and, typed again, off:

```
anthropic · claude-fable-5-2
anthropic · claude-fable-5-2 · 41.2k in / 5.2k out · cache 2.9k · $0.06 · ctx 18%
```

| Usage field | Shows |
|---|---|
| `tokens` | the session's input and output tokens; input does not count tokens read from or written to the provider's cache, output counts reasoning |
| `cache` | the session's input tokens read from the cache |
| `cost` | the session's cost as the provider reported it; `~$0.06` when estimated, at least in part, from the model's prices; left out when neither is known |
| `context` | how full the latest request left the model's context window: dim, yellow from 80%, red from 95%; left out when the window is unknown |

The line is updated after each answer and at the end of each turn. Totals are kept per provider and model, so a session whose model changes (a router, a fallback) still adds up; the line names the latest model and shows the session's totals. The context window and prices come from the hook's config, else from what the model hook lists (`aw.context-window`, `aw.pricing`), asked once a session. Anthropic and OpenAI list context windows where their API gives them but no prices, so set `prices` to see an estimated cost:

```toml
[[hook]]
name = "usage"
kind = "output"
source = "aw:status-usage@0.1"
config = { show_usage = true, turn_summary = true, session_summary = true, prices = { "claude-fable-5-2" = { input = 3, output = 15, cache-read = 0.3, cache-write = 3.75 } } }
permissions = { status = 1, terminal = true }
```

`turn_summary` prints `turn: 3.2k in / 410 out · cache 2.9k · $0.004 · 2 tools · 6.1s · ctx 18%` after each turn, and `session_summary` the totals per model when the session ends; both need `terminal = true`. `fields` picks and orders the usage fields; it can change during a session too, from the next turn, with `/set usage.fields ["tokens", "context"]`. The provider and model always show. `/usage` shows the totals at any time, whether the line shows them or not:

```
› /usage
usage: anthropic · claude-fable-5-2 · 2 requests · 6.4k in / 820 out · cache 56k read / 3k written
context: 32.7k of 200k tokens (16%)
```

`jsonl = "/data/usage.jsonl"` appends a JSON record per answer to a file in an `fs` grant. Removing the entry drops the line. See [Manifests](03-manifests.md#settings-of-aws-components) for every setting.

## Approving tool calls

The default gate asks before every tool call. The prompt names the tool, shows its arguments and identifies the calling hook when applicable. A single `args` list of strings appears as shell-quoted program arguments. A single `command` string appears as a shell command. Other arguments appear as named values. The display escapes control and invisible characters.

The preview shortens long values and nested structures. Press `e` when offered to expand them before choosing. Binary-like values may still appear as a size. Only arguments supplied in the call appear. Fixed program prefixes from configuration, environment variables and secrets resolved by the host are excluded. Arguments themselves can contain sensitive data.

Answer with one key.

| Key | Does |
|---|---|
| `y` | Runs this call. |
| `n`, Enter, Esc | Refuses it. The model is told the call was refused and can carry on. |
| `a` | Runs it, and every later call of the same tool this session. |

To allow tools without asking, give the gate an `allow` list:

```toml
[[hook]]
name = "gate"
replace = true
kind = "gate"
path = "../target/wasm32-wasip3/release/aw_gate_ask.wasm"
config = { allow = ["read_file", "list_dir"] }
```

## Stopping

Ctrl-C while the agent works stops the turn, keeps what was written and returns to the prompt. The driver stops waiting for a running tool and marks it and any remaining calls in the same reply as interrupted. A program already launched may continue until it exits or times out. A second Ctrl-C within two seconds exits aw with code 130. If you have typed something in the input line, Ctrl-C first clears it, and the turn goes on; press it again on the empty line to stop the turn.

When you stop a turn, or it fails, the messages still queued come back into the prompt, so nothing more is sent behind your back. The prompt holds what you had typed and not sent, then each queued message, oldest first, on a line of its own. Edit it as you like; Enter sends it all as one message. Messages the agent had already taken stay in the conversation and don't come back.

When the chat ends, aw prints the session's id in one dim line. The session's state and log are under that id in the aw home (see [The aw home](07-command-reference.md#the-aw-home)).

## One prompt

```sh
aw run -p "summarise notes.txt"
echo "summarise notes.txt" | aw run
```

`-p`, or piped stdin, runs one prompt to completion and exits. Only the final answer goes to stdout, as plain text, so it can be piped on; tool lines go to stderr. A failed turn ends the run with exit code 1. Nobody is there to approve tool calls, so a call the gate would ask about fails with [AW0501](08-error-reference.md#aw0501); allow the tools the run needs in the gate's config instead.

## Serving an agent over stdio

`aw -s` (or `aw run -s`, long form `--stdio`) serves the manifest's agent to another program over stdin and stdout, instead of to a person at a terminal. A hook granted `stdio = true` speaks the protocol; aw's `aw-openresponses` speaks [Open Responses](https://github.com/openresponses/openresponses). [`examples/openresponses.toml`](../examples/openresponses.toml) is a complete manifest:

```sh
make build guest
export ANTHROPIC_API_KEY=...
printf '%s\n' '{"type":"response.create","input":"what is here?"}' \
  | target/debug/aw -s -m examples/openresponses.toml
```

### The session

- The session runs until stdin ends, Ctrl-C or SIGTERM, and then exits with code 0. A turn still running is interrupted first, so its response ends as `response.incomplete` with `incomplete_details.reason = "interrupted"`. A second Ctrl-C exits at once.
- A failed turn does not end the session: its response fails, and the next request runs.
- stdout carries only the protocol hook's lines, one JSON value per line. Nothing else writes it: other hooks' terminal writes go to stderr.
- stderr carries aw's own errors, warnings and notices as JSON lines, one log record each: `{"time", "level", "hook": "aw", "message", "fields"}`, where an error's `fields` hold its `code`, `help`, `location` and `causes`.
- There is no chat: no line editor, status lines, spinner, colour or terminal title. A reload or manifest edit that widens the agent is refused ([AW0230](08-error-reference.md#aw0230)), and gate questions go to the prompt stack.
- `-s` with `-p` is a usage error ([AW0500](08-error-reference.md#aw0500)). For one request, send one line and close stdin.

A hook uses `aw:host/stdio` only with `permissions = { stdio = true }` ([AW0240](08-error-reference.md#aw0240)) and only in `aw -s` ([AW0241](08-error-reference.md#aw0241)). See [Capabilities and limits](04-capabilities-and-limits.md#grants).

### Open Responses (`aw-openresponses`)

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

#### Requests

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

#### Responses

Each request is answered with `response.created` and `response.in_progress`, then the response's items as they stream, then one of:

- `response.completed`;
- `response.incomplete`, `incomplete_details.reason` `max_output_tokens` (the model hit its limit) or `interrupted` (Ctrl-C or SIGTERM);
- `response.failed`, with `error.code` the kind of failure: `unavailable` (rate limited, overloaded or unreachable), `server_error`, `invalid_input`, `denied`, `unsupported` or `hook_failed`. aw's own `AW` code and fix are in the stderr log.

The model's text is a `message` item (`response.output_item.added`, `response.content_part.added`, `response.output_text.delta`, … `response.output_item.done`), its reasoning a `reasoning` item with `response.reasoning.delta` events. `usage` adds up every model call of the turn: `input_tokens` includes cached tokens, also given as `input_tokens_details.cached_tokens`, and `output_tokens_details.reasoning_tokens` counts reasoning. `model` is the model that served the turn. `sequence_number` counts every event of the session.

#### aw's extensions

aw's tools run inside aw, so they are not `function_call` items, which the client would run. They are items of aw's own types, in `output` like any other:

| Item | Fields |
|---|---|
| `aw:tool_call` | `id`, `status`, `call_id`, `name`, `arguments` (JSON text) |
| `aw:tool_result` | `id`, `status` (`completed`, or `refused` when a gate or the model's tool list refused the call), `call_id`, `output`, `is_error`, `duration_ms` |

A question from a gate or another hook is an `aw:approval_request` event: `id`, `response_id`, `text`, `choices` (`key` and `label`), `default` and `source`. For a tool approval it also carries `tool_call` with `id`, `name` and the full `arguments` (a JSON object, or the original string if it is not an object). Clients rendering these unescaped arguments must escape them for their display. `approvals` in the hook's config says who answers:

- `"deny"` (default): aw answers with the choice that declines (keyed `n`, `no` or `deny`, or labelled no or deny) and adds `"auto_denied": true` and the `choice` to the event. A question with no such choice fails the call that asked it.
- `"client"`: the client answers with `{"type": "aw:approval_response", "id": "appr_1", "choice": "y"}`. Lines that come before the answer wait and run after it. Changing `approvals` widens the agent, since it hands the client the approval of tool calls.

| `config` | Default |
|---|---|
| `approvals`: who answers questions, `"deny"` or `"client"` | `"deny"` |

#### Session ids

Response ids are `resp_<session>_<n>`, item ids `msg_…`, `rs_…`, `aw_tc_…` and `aw_tr_…`, and approval ids `appr_<n>`. The hook keeps its id counter and the last response id in its state for the session.

[← Concepts](01-concepts.md) · [Back to contents](contents.md) · [Next: Manifests →](03-manifests.md)
