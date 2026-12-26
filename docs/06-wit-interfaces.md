# WIT interfaces

Hooks and the host meet only at the WIT packages in [`wit/`](../wit). Components written with `aw-sdk` never see them; this page is for reading what crosses the boundary, or for writing a component in another language. The design rules are in [`aspec/architecture/wit.md`](../aspec/architecture/wit.md).

| Package | Where | What |
|---|---|---|
| `aw:hooks@0.2.0` | [`wit/aw-hooks`](../wit/aw-hooks) | the shared types, one interface per hook kind, and `commands` |
| `aw:host@0.1.1` | [`wit/aw-host`](../wit/aw-host) | host services including `state`, `conversation`, `log`, `process`, `terminal`, `status`, `commands`, `manifest`, `stdio` and `turn` |
| `aw:worlds@0.2.0` | [`wit/aw-worlds`](../wit/aw-worlds) | the worlds components target |
| WASI 0.3 | [`wit/deps`](../wit/deps) | `wasi:http`, `wasi:filesystem`, `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:sockets`, and `wasi:config/store@0.2.0-rc.1`, the one interface from before 0.3 |

Components built against an earlier release's packages keep loading. The packages each release shipped are kept, unchanged, in [`wit/released`](../wit/released); see [Versions](#versions). A driver built before `aw:host/turn`, or one that never calls `step`, gets its queued manifest reloads at the turn boundary.

## Hook interfaces

Every function is `async`. Each returns `result<_, hook-error>` except `model.complete`, whose failures arrive in its stream.

| Interface | Functions |
|---|---|
| `driver` | `run()`: runs the session to completion |
| `input` | `next() -> option<message>`: the next user message, or none to end the session. When the driver's call to the head of the stack returns, the host applies run-time setting changes and processes queued reloads at the turn boundary. `take-waiting() -> list<message>`: the messages the user sent while the turn runs that are already waiting, without waiting for more; empty when none wait or the input hook does not queue. A slash command is never taken: it stays queued, with everything after it, for `next` to dispatch. `waiting()`: completes when `take-waiting` would return at least one message, and never completes for a hook that does not queue. A driver may call either between tool steps. They leave reloads and run-time setting changes queued. Middleware passes both on, rewriting messages as it does for `next`; the end of the stack, and the host for an input hook built against `0.1.0`, answers `take-waiting` with an empty list and never completes `waiting`, so a driver still gets every message from `next`, one turn each. |
| `context` | `prepare(request) -> request` |
| `model` | `complete(request) -> stream<model-event>`: every failure, also one before anything streamed, is the stream's `error` event. `models() -> list<model-info>`: the models the backend offers, newest or best first, for `aw init` and `aw add` to pick from; a middleware passes it on, and the end of the stack, or a hook that cannot list, returns `unsupported` |
| `tools` | `list() -> list<tool-spec>`, `call(tool-call) -> tuple<stream<tool-progress>, future<result<tool-result, hook-error>>>`. The host gates every `call` before it reaches the stack (see [Tool calls and gates](#tool-calls-and-gates)); `list` is not gated. `call` answers at once with a stream of the call's progress while it runs and a future that settles exactly once with its result; the stream ends no later than the future settles. The future is the one failure channel: a failed call's stream just ends. A call that did not run has an empty stream and a future already settled with `denied(reason)`: the gates denied it, no gate allowed it, the stack lists no such tool, a gate's answer named another tool, or the caller is a gate, prompt or output hook that does not also join `tools`. A middleware's pass-down to a tool no hook below has fails at the end with `invalid-input`. See [Progress and cancelling](#progress-and-cancelling) |
| `gate` | `check(check-request) -> decision` (`allow(tool-call)` or `deny(reason)`). The host calls it for every tool call; a driver never does. A middleware with no opinion returns what the gates below decide, and the end of the stack denies. An `allow` may change the arguments but not the tool |
| `prompt` | `ask(question) -> string`: the key of the chosen answer |
| `output` | `render(stream<model-event>)`: shows a completion while the driver assembles the message from the same events; a stream that ends without `stop` or `error` was cut short, by the user when `aw:host/terminal.interrupted` completes in the same turn and otherwise by the model. `notify(event)`: `session-start`, `session-end`, `turn-start`, `turn-end`, `tool(tool-activity)`, `error(hook-error)` for a failure that ended a turn, and `custom`. A `tool-activity` is `started(tool-call)`, `progress(tool-update)`, `finished(tool-run)` or `refused(tool-refusal)`; the host reports `started` and `finished` for the driver's allowed calls, the driver reports `refused` and relays `progress`, and the host passes on `progress` only between a call's `started` and `finished`. Output only observes, and the end of the stack shows nothing. |

A component may also export `commands`, beside its kinds or alone. It is not a kind and joins no stack: each hook answers only for its own commands.

| Interface | Functions |
|---|---|
| `commands` | `list() -> list<command-spec>`: the slash commands the hook offers now, each a `name` without `/`, a one-line `summary`, an optional `args-hint` and `ext`; it may change between calls. `invoke(name, args) -> outcome`: runs one, `args` being the rest of the line, trimmed. An `outcome` is `done(option<string>)`, text to show; `submit(message)`, the user's next turn; `choose(command-choice)`, a `question` to ask, then `/<command> <key>` to run with the answer; or `exit`. |

`hook-error` is `unsupported`, `invalid-input`, `backend`, `denied`, `failed` or `unavailable`, each but the first with a message. The main types, in [`types.wit`](../wit/aw-hooks/types.wit):

- `request`: `system` prompts, `messages`, offered `tools`, provider `params` and `meta`.
- `message`: a `role` (`user`, `assistant`, `tool`) and `parts`: text, tool calls, tool results, blobs, thinking, redacted thinking and `custom`. System prompts are only in `request.system`.
- `tool-result`: the `call-id`, `content` as a list of `result-part`s (text, blobs, `custom`), `is-error`, a `status` for the user, and `ext`.
- `model-event`: text and thinking deltas, a thinking signature, redacted thinking, tool calls, `custom` data, usage (input tokens not counting those read from or written to the cache, which have fields of their own; output tokens, reasoning included, with `reasoning-tokens` apart; the model, a reported cost and `ext`), the stop reason (`end-turn`, `tool-use`, `max-tokens`, `refusal` or `other(name)`), or an error.
- `tool-spec`: a name, a description, a JSON Schema and `ext`; `tool-call` carries JSON arguments.
- `tool-progress`: what a running call reports, every field optional (an item with none is valid and shows nothing new): `output`, the output since the last item, as `tool-output`s, each a `stream` (`stdout` or `stderr`) and its `text`; `status`, where the call is in one line, such as `12/40 tests`; `done`, the fraction done from 0.0 to 1.0; `deadline`, a `tool-deadline` of `left-ms`, the milliseconds left before the call is killed, counted from when the item was sent, and `limit-ms`, the whole limit; and `ext`. `tool-update` is a `call-id` and its `progress`, as the output stack sees it.
- `check-request`: the `call`, the `spec` of the tool called, the call's `origin` (the name of the hook that made it, set by the host; none when the driver made it for the model), and `ext`. A hook that is neither the driver nor a gate and calls `gate.check` itself is named as the `origin` by the host, whatever it wrote there. Only the driver and the hooks of the `input` and `output` stacks may call `input` and `output`: any other hook's call fails with `denied`.
- `tool-activity` carries the approved call in `started` and its result and host-measured duration in `finished`. The host sends these to the driver's output stack. A driver reports `refused` for a call that did not run. Older drivers that send their own `started` keep reporting that call themselves.
- `question`: the `text`, `choices`, `default-key`, the `source` that asks, and `ext`. The host sets `source` to the asking hook's name for every hook but a gate, which writes the hook whose call it asks about, and a prompt hook passing a question on; a prompt hook can show it as who is asking. `aw.tool-call` carries a tool approval's id, name and full arguments; text also includes a preview for prompt hooks that do not read it.
- `model-info`: a model's `id`, as the hook's config names it, an optional `label` to show, and `ext` (see below).
- `ext`: a list of `(key, value)` pairs, the key namespaced (`mcp.annotations`, `anthropic.cache`) and the value JSON. `custom` is a namespaced `type` with JSON `data`. Both carry data the other types have no field for, so it needs no new version.

### Namespaced `ext` keys

Keys starting `aw.` are aw's own; every other key is namespaced by whoever defines it (`anthropic.cache`, `mcp.annotations`). The `aw.` keys so far:

| Key | In | Value |
|---|---|---|
| `aw.effect` | `tool-spec.ext` | whether a call to the tool can be repeated, a JSON string: `"pure"`, it only reads; `"idempotent"`, repeating it with the same arguments changes nothing more; `"once"`, repeating it may do its work twice. Without the key, or with any other value, a tool counts as `once`. It is information for other hooks, never a grant: it changes no permission and no gate decision. `ToolSpec::with_effect` and `ToolSpec::effect`, with `aw::Effect`, and `#[effect(…)]` in `#[aw::tools]`. |
| `aw.tool-call` | `question.ext` | The full approval call as a JSON object containing `id`, `name` and `arguments`. Escape arguments before display. See `Question::with_tool_call` and `Question::tool_call`. |
| `aw.confirm` | `question.ext` | A JSON list of the choice keys that take effect only after Enter, such as `["a"]` for the default gate's "always". A prompt hook that does not read it takes the key at once. See `Question::confirm_choice` and `Question::needs_confirm`. |
| `aw.interrupted` | `tool-result.ext` | JSON `true` for an interrupted call. See `ToolResult::interrupted` and `ToolResult::is_interrupted`. |
| `aw.provider` | `usage.ext` | the provider that served the completion, a JSON string such as `"anthropic"`, `"openai"`, `"ollama"` or `"openrouter"`. aw's model hooks set it; `aw-model-openai` takes it from its `provider` config, else names it after the server. `Usage::with_provider` and `Usage::provider` in `aw-sdk`. |
| `aw.context-window` | `model-info.ext` | the most tokens a request to the model may hold, a number. `ModelInfo::with_context_window` and `ModelInfo::context_window`. |
| `aw.pricing` | `model-info.ext` | what the model costs in US dollars per million tokens: `{"input": 3, "output": 15, "cache-read": 0.3, "cache-write": 3.75}`; the cache prices are optional, and cached input without one is priced as input. `ModelInfo::with_pricing` and `ModelInfo::pricing`, with `aw::Pricing`. |
| `aw.purpose`, `aw.thread` | `request.meta` | what a request is for, for hooks that route, cache or account for requests. |

## Worlds

[`worlds.wit`](../wit/aw-worlds/worlds.wit) has one world, `hook`, with everything a hook may import: the WASI 0.3 CLI imports, `wasi:http/client`, `wasi:config/store`, every `aw:host` interface and every hook kind but `driver`. Each kind has a world of its own that includes `hook` and exports the kind: `world gate { include hook; export aw:hooks/gate@0.2.0; }`. A component only imports what it uses, and the host grants nothing a manifest does not. A middleware imports its own kind, and the host links that import to the next hook of the stack. The worlds are a package of their own because they name both `aw:hooks` and `aw:host`, and `aw:host` uses the `aw:hooks` types.

A component may export several kinds, such as `output` and `prompt`. A manifest entry joins every stack its component exports, as one instance, unless its `kind` narrows it.

A component may import any kind's interface but `driver` to call the head of that kind's stack, and every `aw:host` interface and the WASI 0.3 interfaces. A component importing anything else is refused with [AW0306](08-error-reference.md#aw0306), and a WASI 0.2 component with [AW0304](08-error-reference.md#aw0304). `aw:host/grants`, which `aw:host@0.1.0` once had for hooks to read their scheme grants, is gone at every version, since aw now enforces every grant itself: a component importing it is refused with [AW0326](08-error-reference.md#aw0326) and must be rebuilt against the current `aw-sdk`.

## Tool calls and gates

The host routes every `tools.call` through the gates, whichever hook makes it:

1. A call from a gate, prompt or output hook that does not also join `tools` returns `denied`, and no gate is asked.
2. The host lists the tools of the stack the call goes to. A tool it does not list returns `denied`, and no gate is asked. Each name in the list is one hook's: two hooks of a stack that offer the same name stop the session from starting ([AW0154](08-error-reference.md#aw0154)), and a name a hook starts to offer later, when another hook has it, is left out of the list with a warning.
3. The host sends a `check-request` to the head of the gate stack the caller's `uses` binds, else the main one, with the listed `spec` and, unless the caller is the driver, the caller's name as `origin`. With no gate, the end of the stack denies.
4. `deny(reason)` returns `denied(reason)`. An `allow` naming another tool returns `denied`. Otherwise the allowed arguments run, under the call's own id and tool name.

A tools middleware that passes down the call it was given, still in flight, with the same id, tool and arguments, goes straight to the next tools hook, once: the gates judge each call once, and the same call passed down again is gated as the middleware's own. Any other call it makes, changed or new, takes the route above with the middleware as `origin`. When the host refuses a call from a hook other than the driver, it logs it at `warn` and sends `tool(refused(…))` to the output stack, its reason naming the hook; the driver reports its own refusals. A driver that still calls `gate.check` itself keeps working, but its gates run twice for each call.

### Progress and cancelling

A tools hook writes the call's progress to the stream it returned and settles the future with the result. The host passes the progress up hook by hook, through every middleware, to whoever made the call, and reads nothing in it except to keep each item within 16 KiB: output over that is cut, keeping its end and marking the cut with `…`, a status keeps its start, and `ext` entries that no longer fit are dropped. A call stays in flight in the hook it was passed to until its future settles, so a middleware may pass it on ungated even after its own export has returned.

The driver relays a call's progress to the output stack as `tool(progress(tool-update))`, never into the conversation: the model sees only the result. aw-sdk's `aw::driver::run_tool` does this, at most once per call every 100 ms.

Dropping the stream alone only means nobody shows the progress: the host takes the items the hook still writes and discards them. Dropping both the stream and the future cancels the call:

1. From then on the host answers every write to the progress stream `dropped`, also a zero-length write, which a hook keeps pending to learn of it. A hook that sees it drops the call's work, and with it the child processes it holds, which the host kills. The calls that call made further down the stack are cancelled at once the same way, since nothing waits for them either.
2. If the hook has not ended the call 250 ms later, the host kills every child process the hook started during that call and still holds. A hook that ended the call in time keeps what it chose to keep, such as a server started for later calls.

A hook built against `aw:hooks@0.1.0` cannot be told, so the child processes its call started are killed at once. aw kills each process together with its process group, so with the processes it started, except one that moved itself to another group or session.

## Host interfaces

| Interface | Gives |
|---|---|
| `aw:host/state` | the calling hook's own key-value store, outliving any instance: `get`, `set`, `delete`, `keys(prefix)`. The host scopes keys to the hook's manifest name, so no hook reaches another's. |
| `aw:host/conversation` | the session's messages: `messages`, `length`, `tail(count)`, and, for the driver or a hook granted `conversation = "write"`, `append(message)` and `replace(messages)` |
| `aw:host/log` | `log(level, message, fields)` into the session log |
| `aw:host/terminal` | terminal capabilities, `read-line`, `read-key`, and writes to stdout and stderr. `read-line` returns the line as typed, slash commands included, or none at Ctrl-D and at the end of a one-shot or piped input; the input hook dispatches slash commands. The user's next message (a queued line, a suggestion, a one-shot prompt) goes only to a hook that joins `input`; any other hook's `read-line` is a question that only a line typed for it answers. In a chat the user can send lines while a turn runs, and the host queues them: `read-line` returns the first queued line at once, without reading; `queued() -> list<string>` peeks at the lines nothing has read yet, oldest first; `take-queued(count) -> list<string>` removes and returns the first `count` (all, when fewer are queued), leaving lines queued since the peek behind them; and `line-queued()` completes when a line is queued, at once if one is. An input hook answers `input.take-waiting` by peeking, then taking the plain lines before the first that starts with `/`, and `input.waiting` with `line-queued`. Lines taken either way are shown to the user as sent at that point. When Ctrl-C stops a turn, or it fails, the host gives the lines still queued back to the user, so they are no longer queued. Outside a chat (`-p`, piped stdin, `aw -s`) nothing is ever queued and `line-queued` never completes. `read-key` returns a `key`: `char(c)`, `enter`, `escape`, `tab`, `up`, `down`, `left`, `right`, or `named(name)` with `backspace`, `delete`, `home`, `end`, `page-up`, `page-down`, `back-tab`, `insert` or `f1` to `f12`. `suggest(text)` suggests the user's next message: the next `read-line` shows it as a dim placeholder the user takes with Tab, the last call before it wins, and it is gone once that line returns; the host keeps plain text, the first line, at most 200 characters, and ignores it without a chat. Reading, writing and the queue functions need `permissions = { terminal = true }`, and `suggest` its own `permissions = { suggest = true }`, without which they return `io` naming the grant; the queue functions have no error, so without the grant `queued` and `take-queued` return nothing, `line-queued` never completes, and the user is told of the refusal; `get-info` and `interrupted` need none; `get-info`'s `live` says whether the session runs until its input ends (a chat or `aw -s`), so a failed turn does not end it. Written text keeps newlines, tabs, `\r`, styling (`ESC [ … m`) and erase-line (`ESC [ 2K`); every other control character and escape sequence is removed. `set-live(lines) -> result<_, error>` (not `async`, needs the `terminal` grant) replaces the calling hook's live lines: lines drawn directly under the cursor's line while something runs, such as the last lines a running tool printed, and redrawn around everything else written; an empty list removes them. Each hook has its own lines, drawn in manifest order, so no hook draws into another's. Each line keeps only styling: the host removes carriage returns, erase-line, newlines and every other control character and escape sequence, wraps it to the terminal's width and drops lines past the 20th. The host hides the lines while a question is on screen, and removes a hook's lines when its instance ends and at the end of every turn; outside a chat, or when stderr is not a terminal, nothing is drawn and the call succeeds. |
| `aw:host/status` | `set(lines)`: replaces the calling hook's status lines, kept on screen under the input and the spinner; an empty list removes them. A line is a list of `span`s, each `text` with a `color` (`default`, `accent`, `success`, `warning`, `error`, `muted`) and `bold`. Needs `permissions = { status = N }`; more than N lines, or any without the grant, returns `denied` and shows nothing. A line keeps at most 1 KiB of text. |
| `aw:host/process` | `spawn` of a granted program, with its standard streams, `wait`, `kill`, and `time-limit() -> u64`: the hook's `call_timeout_ms`, how long `wait` waits before the host kills the child, which a tool reports as its deadline. A kill reaches the child's whole process group. A child that ends by itself leaves the processes it started running, and its output streams end with what was written by then |
| `aw:host/commands` | the session's slash commands, for the input hook. `list() -> list<command-info>`: every command, sorted, each with its `name` (`<hook>:<name>` when two hooks offer it), `summary`, `args-hint` and `source` (`aw` or the hook's name); needs no grant. `run(line) -> option<outcome>`: runs a slash line through aw's `/set`, a setting's command such as `/model`, or the hook that offers it, which runs it with its own grants; none when the line is not a command, such as `/etc/hosts: what is it?`. Its `error` is `unknown(name)`, `failed(message)`, already shown to the user, or `denied`: `run` needs `permissions = { terminal = true }`. |
| `aw:host/turn` | `step: async func() -> step-outcome`. The session's driver calls this after every tool call of the step has returned and it has appended all the results to the conversation, before requesting the next completion. `reloaded` means a queued reload applied. List tools again before the next completion. `deferred` means the reload is still queued for the turn boundary. `unchanged` means the call applied nothing, for example when nothing was queued, the reload was declined or refused, the caller was another hook, or another hook still had a call in flight. Only batches affecting model, context, tools or gate hooks, with no `[aw]` changes or restart, can apply here. `step` needs no grant. |
| `aw:host/manifest` | the running agent's manifest file, for a hook granted `manifest = true`. `current() -> string`: the file as written, then the default hooks below it as comments. `preview(edits) -> summary` and `apply(edits) -> summary`: what a batch of `edit`s changes, and making it; `undo() -> summary` restores the file as it was before the last batch. `available() -> list<component-info>`: aw's published components, each with its `source`, the `entry` line that names it in a `[[hook]]` table, its `kinds`, a one-line `description`, the `grants` it asks for and the `config` keys it reads (`config-key-info`: `key`, `doc`, what it `takes` in words, with where it takes secrets and an example for a structured key, its `default`, whether it is `required`, and `secret`, whether it takes a secret reference anywhere). `reference() -> hook-reference`: every key this aw reads in a `[[hook]]` table (`hook`), its `permissions` and its `limits`, each a `manifest-key`: the `key`, what it `takes` in words, its `default`, an `example` line such as `call_timeout_ms = 300000` and its `doc`. An `edit` is `add-hook(add { toml, position })`, `remove-hook(name)`, `set-config(set-config { hook, key, value })`, `unset-config(config-key)`, `set-permissions(hook-toml)`, `set-limits(hook-toml)`, `move-hook(move { hook, position })` or `set-binding(hook-toml)` (`stack` and `uses`); fragments are TOML, a whole table or its keys; a `position` is `first`, `last`, `before(name)` or `after(name)`. A `summary` gives the batch's `class` (`narrowing`, `neutral`, `widening`), its `applies` value of type `applies-at`, the file's unified `diff` (secret templates redacted) and a `changes` list with one line per change. `next-step` means it may apply at the driver's next step boundary if the driver offers one, otherwise at the next turn. `next-turn` means it applies at the next turn boundary. `restart` means it can take effect only when aw restarts. `apply` asks the user first when the batch widens, writes the file, and queues the reload. Its `error` is `denied` (no grant, or an edit of the hook's own entry or of one holding `manifest`), `invalid`, `conflict` (the file changed on disk), `needs-approval` (widening without a chat), `declined` or `failed`; each carries aw's message. All six functions are `async`. |
| `aw:host/stdio` | stdin and stdout as lines, in stdio mode (`aw -s`): `read-line() -> option<string>`, the next line without its newline, none at the end of input; `write-line(line)`, one line written and flushed. Reads and writes from several hooks are serialized. A line must be UTF-8 without `\n` or `\r`, at most 16 MiB; a read line that is not is skipped and returned as `invalid`. Its `error` is `unavailable` (not `aw -s`), `denied` (no `permissions = { stdio = true }`), `invalid(message)` or `closed`. All calls are `async`. |

## Metadata

A component may carry `aw:metadata` custom sections holding JSON. `permissions` lists what it asks to be granted, in the form of a manifest grant:

```json
{"aw": 1, "requires": [">=0.2"], "permissions": {"http": ["api.anthropic.com:443"], "fs": [{"mode": "rw"}], "process": ["git"], "status": 1}}
```

An `fs` request names its `mode` and, optionally, the `guest` path the component expects; without one, the component sees whatever directory the user grants at its host path.

`aw` is the version of each object's format: 1 (an object without it is read as 1), or 2 for a `config` object that uses the type grammar below. This aw reads both. `aw-sdk` writes `config` as version 2 and every other object as version 1, so an aw from before version 2 refuses a component built with it as too new, instead of misreading its config. `requires` lists semver requirements on aw's version, all of which must hold. aw refuses a component whose metadata version it does not know, or whose `requires` it does not meet, with [AW0316](08-error-reference.md#aw0316). `"conversation": "write"` asks to write the conversation, `"status": N` to show N status lines, and `"terminal": true`, `"suggest": true` and `"manifest": true` the grants of those names. Requests grant nothing; `aw inspect` shows them and `aw add` offers them.

A model component may also carry `setup`: presets that `aw init` and `aw add` set its hook up from. Each names the provider, the config key its model id goes in, the models it suggests (the first is recommended), and optionally where its API key comes from, where its endpoint is, the hosts it talks to and literal config:

```json
{"setup": [
  {"id": "openai", "label": "OpenAI", "model": "model", "models": ["gpt-6.2-astra"],
   "key": {"env": "OPENAI_API_KEY", "config": "api_key"},
   "endpoint": {"config": "base_url", "default": "https://api.openai.com/v1", "env": "OPENAI_BASE_URL"}},
  {"id": "ollama", "label": "Ollama", "model": "model", "models": ["qwen3:8b"],
   "endpoint": {"config": "base_url", "default": "http://localhost:11434/v1", "env": "OLLAMA_HOST"}}
]}
```

`id` is a lowercase name, `label` what setup shows. `key` writes `{ env = "<env>" }` to config key `config`: aw never reads or writes the key itself, only checks that the variable is set. `endpoint` writes its URL to config key `config`; when the variable `env` is set, its scheme, host and port (and path, if it has one) replace the default's, and an address it cannot read is [AW0130](08-error-reference.md#aw0130). The hook is offered an `http` grant for the endpoint's host and port, and for each `host:port` in `http`. `config` holds literal strings, numbers and booleans only: no tables, so no secret references. aw refuses a component with invalid presets or commands with [AW0309](08-error-reference.md#aw0309). The presets of aw's default model components are copied into each release, pinned with their digests, so first-run setup needs nothing fetched.

An input component may carry `commands`: the slash commands its input hook answers itself, each a `name` without the `/` and a one-line `summary`. The chat completes and lists them:

```json
{"commands": [{"name": "help", "summary": "list these commands"}, {"name": "quit", "summary": "end the chat"}]}
```

A component may carry `outermost`: the hook kinds in whose stacks it asks to stand above every other hook, because it needs to see every call of the stack:

```json
{"outermost": ["model", "tools"]}
```

It grants, moves and refuses nothing. `aw check` warns when a manifest puts another hook above it in such a stack, and `aw inspect` shows the list. Lists in several objects are merged. A kind the hook does not join has no effect; a name that is no hook kind is [AW0309](08-error-reference.md#aw0309).

Any component may carry `settings`: config keys users may change with a flag, such as `--model`, or during a session, with `/set <hook>.<key>` or a command such as `/model`:

```json
{"settings": [{"key": "model", "doc": "The model to use", "type": "string", "flag": true, "runtime": true, "command": true, "values": "models"},
  {"key": "effort", "doc": "How much effort", "type": {"enum": ["low", "high"]}, "default": "low", "flag": true, "runtime": true, "command": true}]}
```

`type` is `string`, `bool`, `int`, `float`, `json` or `{"enum": [...]}`, and `default` must be of it. `flag` and `command` are `true` (named after the key, with `-` for `_` in a flag), a name, or `false`, the default; a command needs `runtime`, which lets the setting change during a session. `values` is what a picker offers: a list, or `"models"` for the hook's own `models()`, else its presets' models. `secret` marks a key holding a secret, which can have no flag or command and is never `runtime`. When a component declares `config`, every setting must name one of its declared keys and the two types must agree: a `string` or `bool` setting with a key of the same type, an `int` or `float` setting with an `int` or `float` key, an `enum` setting with a key of the same `enum` or a `string` key, and a `json` setting with a `list`, `map`, `table` or `any` key, against whose type its value is then checked at every depth. A setting's `default` must be a value of the key's type too, and a config key that takes a secret anywhere is never a setting. aw refuses a component with an invalid setting with [AW0320](08-error-reference.md#aw0320). A changed setting starts a new instance of the hook at the end of the turn, with the new config and the same state and grants.

Any component may carry `config`: every config key it reads, settings included. aw checks each hook's `config` against it before the hook starts, and the model sees it through `manifest_available`:

```json
{"aw": 2, "config": [
  {"key": "api_key", "doc": "The API key, from a secret.", "type": "secret", "required": true},
  {"key": "shell", "doc": "The shell that runs each command.", "type": {"list": "string"}, "default": ["sh", "-c"]},
  {"key": "user_agent", "doc": "The User-Agent header.", "type": "string", "default_doc": "aw/<version>"},
  {"key": "headers", "doc": "Headers by host.", "type": {"map": {"map": "secret"}}, "default": {}},
  {"key": "prices", "doc": "Prices per model.", "type": {"map": {"table": [
    {"key": "input", "doc": "Dollars per million input tokens.", "type": "float", "required": true},
    {"key": "cache-read", "doc": "Dollars per million tokens read from the cache.", "type": "float"}]}}, "default": {}},
  {"key": "mcpServers", "doc": "Servers by name.", "type": {"map": {"any": {"secrets": true}}}, "default": {}},
  {"key": "plugin", "doc": "Set by aw.", "type": "any", "hidden": true}]}
```

Each entry has a `key`, a `doc` and a `type`, and may have a `default`, a `default_doc`, `required` and, at the top level only, `hidden`. `type` is one of:

| `type` | Takes |
|---|---|
| `"string"`, `"bool"`, `"int"`, `"float"` | a string, true or false, a whole number, a number (a whole number too) |
| `"secret"` | a string or a secret reference, `{ env = "NAME" }` with an optional `format`, which aw resolves to a string |
| `{"enum": ["a", "b"]}` | one of these strings (at least one, no two the same) |
| `{"list": T}` | a list, each item of type `T` |
| `{"map": T}` | a table of any names, each value of type `T` |
| `{"table": [entry, …]}` | a table of exactly these entries' keys (no two the same), each of its own type; `required` ones must be there |
| `"any"` | any value, which aw does not look inside; no secret references in it |
| `{"any": {"secrets": true}}` | any value, with secret references anywhere in it (`{"secrets": false}` is `"any"`) |

Types nest up to 16 levels. Every object is closed: an entry or a type with a field not listed here, or a type object with two fields, is invalid. A key is letters, digits, `-` and `_`, at every depth. `default` is the value when the key is left out and must be of its type (never `null`; a `table` default holds only its keys and includes every required key; a `secret` default is a literal string); `default_doc` says it in words when it is worked out at run time; a `required` key has neither. `hidden` and the legacy `secret` flag are top-level-only fields, even when false. `hidden` marks a key that aw sets itself, which is checked but not listed. Version 1 spellings are still read: `"strings"` is `{"list": "string"}`, `"json"` is `"any"`, and `"type": "string", "secret": true` is `"secret"`.

A secret reference is accepted only where the type is `"secret"` or inside `{"any": {"secrets": true}}`, so declare as few such positions as the component needs: each is a place a user's secret can be sent. `aw inspect` lists them, a `*` standing for any name or list item and `.**` for anywhere inside: `api_key`, `headers.*.*`, `mcpServers.*.**`. At the top level, a key the component does not read, a value of the wrong type and a missing required key are refused with [AW0146](08-error-reference.md#aw0146); inside, with [AW0147](08-error-reference.md#aw0147) and [AW0148](08-error-reference.md#aw0148); a malformed reference with [AW0149](08-error-reference.md#aw0149), one where the component takes none with [AW0150](08-error-reference.md#aw0150), and an invalid `format` with [AW0151](08-error-reference.md#aw0151). This happens at start, at a reload and before a manifest edit is written; a required top-level key that is also a setting may be left out, for a flag to supply it. A component without `config` is not checked, but takes references anywhere and still has malformed ones refused. aw refuses a component with an invalid declaration with [AW0320](08-error-reference.md#aw0320).

## Session files

Each session keeps its data under `sessions/<id>/` in the state directory, in formats any language reads:

- `hooks/<hook>/<key>`: one file per `aw:host/state` key, holding the bytes the hook stored. `aw-sdk` stores JSON. Hook names and keys are written with every byte other than `a-z 0-9 . _ -`, a leading `.` and the first letter of a Windows device name (`con`, `nul`, `com1` …) as `%XX`, so `plugin:gate` is `plugin%3Agate` and `Trace` is `%54race`.
- `conversation.jsonl`: the conversation, as an append-only log. The first line is the header `{"version":1}`; each line after it is one message, oldest first:

```json
{"version":1}
{"role": "user", "parts": [{"type": "text", "text": "what is in this picture?"}, {"type": "blob", "mime": "image/png", "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}]}
{"role": "assistant", "parts": [{"type": "thinking", "text": "…", "signature": null}, {"type": "tool-call", "id": "toolu_1", "name": "read_file", "arguments": "{\"path\":\"notes.txt\"}"}]}
{"role": "tool", "parts": [{"type": "tool-result", "call-id": "toolu_1", "content": [{"type": "text", "text": "buy milk"}], "is-error": false, "status": null}]}
```

- `blobs/<sha256>`: the bytes of each blob part, in a file named by their SHA-256 as 64 lowercase hex digits. A blob is written once, through a temporary file, and shared by every message that holds the same bytes.
- `lock`: locked by the aw process that runs the session for as long as it runs.
- `session.json`: what the session runs, so that `aw --resume` can carry it on. aw writes it when the session starts, and again when a resumed session has another driver or directory, through a temporary file and a rename:

```json
{"version":1,"id":"0193f3c2-6b1e-7c40-9a51-2f0d8c7e4b19","created":"2026-12-24T10:31:00.000Z","cwd":"/home/me/src/a","manifest":{"path":"/home/me/src/a/aw.toml","name":"aw","chosen":false},"driver":{"hook":"driver","digest":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}}
```

`created` is when the session first started, in UTC, and `cwd` the directory aw last ran it in. `manifest` has the absolute path and the name of the manifest, and whether you chose it (`chosen`); it is `false` for one aw picked up itself, which needs your approval, also when the session is resumed. `driver` has the name of the driver hook that last ran the session and its component's SHA-256. A record with a `version` the reader does not know, or that is not a record at all, is an error ([AW0155](08-error-reference.md#aw0155)). A session without one was made by an aw from before `--resume` and cannot be resumed.

`role` is `user`, `assistant` or `tool`. Each part has a `type` and the fields of that case of `aw:hooks/types.part`, named as in WIT: `text` (`text`), `tool-call` (`id`, `name`, `arguments` as JSON text), `tool-result` (`call-id`, `content`, `is-error`, `status`, and `ext` when not empty), `blob` (`mime`, and `sha256`, which names the file in `blobs/` holding its bytes), `thinking` (`text`, `signature`), `redacted-thinking` (`data`) and `custom` (`custom-type`, `data` as JSON text). A tool result's `content` is a list of parts of type `text`, `blob` or `custom`; `ext` is a list of `[key, value]` pairs.

How aw writes the log, and what a reader can rely on:

- An append writes its lines, each ending in a newline, in one write and syncs the file before it returns. A message's blobs are written before its line.
- A replace (such as compaction) writes the whole log to `conversation.jsonl.tmp`, syncs it and renames it over the log, so a reader sees the log before or after it, never part of it.
- A last line with no newline that does not parse is an append a crash cut short: readers ignore it, and aw truncates it away before its next append. A bad or missing header, a header with a `version` the reader does not know, a complete line that is not a message, or a blob whose file is missing or does not hash to its name is an error ([AW0314](08-error-reference.md#aw0314), [AW0315](08-error-reference.md#aw0315)).
- One aw process at a time uses a session: it takes an exclusive lock on `lock` and holds it until it exits, and a second aw on the same session fails with [AW0221](08-error-reference.md#aw0221) instead of waiting. Within the process every read and write of the conversation goes through one lock, so the order of the messages in memory is the order of the lines on disk.

## Versions

While aw is 0.x, every change to a WIT package is a new version of it, and the host keeps an adapter for each version it has shipped, so components built against an older one keep loading. Data that adds to what crosses the boundary without changing its meaning goes in an `ext` list or a `custom` value instead, and needs no new version.

| Package | Current | Shipped and adapted |
|---|---|---|
| `aw:hooks` | `0.2.0`: `tools.call` returns the progress stream and the result future, `tool-activity` has `progress`, with the types `tool-progress`, `tool-output`, `output-stream`, `tool-deadline` and `tool-update`; and, since `0.1.0`, `input.take-waiting` and `input.waiting` | `0.1.0` |
| `aw:host` | `0.1.1`: adds to `0.1.0` the terminal queue functions, `terminal.set-live`, `child.time-limit`, `turn.step` and `manifest.summary.applies` | `0.1.0` |
| `aw:worlds` | `0.2.0`, naming `aw:hooks@0.2.0` and `aw:host@0.1.1` | `0.1.0` |

A component built against `aw:hooks@0.1.0` links as it is, through the host's adapter. Only two functions differ:

- `tools.call` returns only the result in `0.1.0`. A `0.1.0` tools hook is answered for with an empty progress stream and its result as the future; a `0.1.0` caller gets the result and no progress. A `0.1.0` tools hook cannot learn that its call was cancelled, so its call's child processes are killed at once (see [Progress and cancelling](#progress-and-cancelling)).
- `tool-activity` has no `progress` case in `0.1.0`. The host never sends progress to a `0.1.0` output hook, and so the output hooks after it in the stack do not see it either; every other event reaches it as before.

A `0.1.0` input hook does not export `take-waiting` or `waiting`, and the host answers them for it as the end of the stack would. `aw:host@0.1.1` only adds functions, so a component importing `aw:host@0.1.0` links unchanged.

[← Writing hooks](05-writing-hooks.md) · [Back to contents](contents.md) · [Next: Command reference →](07-command-reference.md)
