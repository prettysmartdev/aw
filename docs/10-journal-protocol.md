# The journal protocol

[`aw-journal`](03-manifests.md#restarting-a-killed-run) records each model and tool call of a run with an HTTP service, and replays the ones the service already has a result for. aw ships no such service. This page is for people who write one: the requests, what each answer does, and what a service has to decide. A [complete example](#the-example-service) is in the repository.

**The service sees everything the model sees**: the system prompt, the conversation, every tool's arguments and results, with whatever files and secrets are in them. What it stores is as sensitive as the conversation itself. It can also put words in the model's mouth, since a replayed answer is acted on as if the model had just given it. Run it where you would keep the conversation, let only its owner read what it stores, and serve it over `https` unless it is on the same machine.

## What it is for

Before each call the component asks the service whether the call may run, and after the call it gives the service the result. That is enough for:

- **Restarting a killed run.** Started again with the same prompt, the run goes through its finished calls without repeating them, and carries on at the first one that was not stored.
- **A record** of what an agent asked, was told and did.
- **Repeating a run** without a model, from what is stored.
- **[Carrying a conversation on](03-manifests.md#carrying-a-conversation-on)** in a new run, on any machine, when the service also gives out the history.

The service decides and the component obeys: it never compares inputs or judges for itself whether a call is safe to repeat.

## Requests

Version 1 has three requests: two about calls, each a `POST` with a JSON body, and a `GET` for the history, which only a hook with `history = true` sends. The hook's `url` comes before the path, so `https://journal.example/aw` gives `https://journal.example/aw/v1/calls/begin`. With a `token` in the hook's config, every request carries `Authorization: Bearer <token>`. The token is also what tells the service which run is asking: aw sends no other name for it. aw sends the token over plain `http` only to its own machine, or, unencrypted, to the one host the hook's [`plain_http_host`](03-manifests.md#restarting-a-killed-run) names. Redirects are not followed.

In the bodies of the two `POST`s `kind` is `"model"` or `"tool"`, and `key` names the call within its run. Take the two together: a key belongs to its kind.

Ignore fields you do not know, in a body and in what it holds: a later aw may send new ones within version 1.

### `POST /v1/calls/begin`

Asks whether a call may run. For a model call:

```json
{"kind": "model", "key": "model/1", "name": null, "effect": null,
 "input": {"system":["You are a helpful assistant."],"messages":{"base":null,"new":[{"role":"user","parts":[{"type":"text","text":"what do my notes say?"}]}],"sha256":"6aef83c3d51ebf8dbb14ceb6376602c5c6127a3b8fb67a58dfb368212d42526d"},"tools":[{"name":"read_file","description":"Reads a file.","input-schema":"{\"type\":\"object\"}","ext":[["aw.effect","\"pure\""]]}],"params":[["max-tokens","1024"]],"meta":[]},
 "input_sha256": "20e72a7e86ac427468aa345da42446f90f10153ff9830ba0d2c90eae55aa3ab5"}
```

For a tool call:

```json
{"kind": "tool", "key": "toolu_01", "name": "read_file", "effect": "pure",
 "input": {"id":"toolu_01","name":"read_file","arguments":{"path":"notes.txt"}},
 "input_sha256": "92c680d4f676096882471d181da8b459af0d5340aa16469d6755c3a85fb892c3"}
```

Every field is always there, but for `system` and `tools` in the `input` of a model call.

| Field | Holds |
|---|---|
| `name` | The tool's name. For a model call, the request's `model` parameter, or `null` without one, as with aw's own hooks: there the model is a setting of the model hook, and the stored `usage` event names it. |
| `effect` | The [effect](05-writing-hooks.md#saying-whether-a-call-can-be-repeated) the tool declares: `"pure"`, `"idempotent"` or `"once"`. A tool that declares none is `"once"`. `null` for a model call. |
| `input` | For a tool call, its `id`, `name` and `arguments`: the JSON the model wrote, or a string with the text when that is not valid JSON. For a model call, [what is new in the request](#what-is-new-in-a-model-call), with the names of [`aw:hooks/types`](06-wit-interfaces.md): `system`, `messages`, `tools`, `params` and `meta`. `input-schema` and the values in `params`, `meta` and `ext` are strings, also where they hold JSON. |
| `input_sha256` | The [hash of `input`](#the-hash-of-an-input). |

The answer is any `2xx` status with one of these bodies. Other fields are ignored.

| Answer | What aw does |
|---|---|
| `{"action": "run"}` | Makes the call. `end` follows if it finishes. |
| `{"action": "replay", "output": …}` | Does not make the call, and uses `output`: what `end` was given for this `kind` and `key`. |
| `{"action": "unknown"}` | For tool calls only. Does not make the call, and tells the model: "This call was cut off before its result was stored. It may have taken effect. Check before you try it again." No `end` follows, so note the answer and give the same one each time. |

Any other status [refuses](#refusing-a-call) the call.

### What is new in a model call

Each model call has the whole conversation in it, with the system prompt and every tool. Sent as it is, all of that would cross again and again. A `begin` says instead what the call has in common with an earlier one, its base, and what is new. In `input.messages`:

| Field | Holds |
|---|---|
| `base` | An earlier model call and how much of its conversation this one starts with: the first `count` messages of the call `key`. `null` when everything is in `new`. |
| `new` | The messages after those, in order. |
| `sha256` | The [chain](#the-chain) over all messages, those of `base` and the new ones. It names the whole conversation. |

`system` and `tools` are left out when they are those of the base, each for itself, and whole when they differ. The base may have left them out too: then they are those of its own base. With the base `null` both are always there, so refuse a call without them. `params` and `meta` are always whole.

The call above is the first of its run, so it has no base. The next one, after the tool call, adds the model's answer and the tool's result, with the same system prompt and tools:

```json
{"kind": "model", "key": "model/2", "name": null, "effect": null,
 "input": {"messages":{"base":{"key":"model/1","count":1,"sha256":"6aef83c3d51ebf8dbb14ceb6376602c5c6127a3b8fb67a58dfb368212d42526d"},"new":[{"role":"assistant","parts":[{"type":"text","text":"Let me look."},{"type":"tool-call","id":"toolu_01","name":"read_file","arguments":"{\"path\":\"notes.txt\"}"}]},{"role":"tool","parts":[{"type":"tool-result","call-id":"toolu_01","stored":"toolu_01"}]}],"sha256":"cc237fe3ffcab1c8c83c4a3eb67fbc23088f7154ce335caec8e567c60781b2f3"},"params":[["max-tokens","1024"]],"meta":[]},
 "input_sha256": "3ece1c816b36199074e5bcfe2a56ecd6ba5f29e56caf14365dab7ffebe69cabe"}
```

The component remembers the last four model calls of the session that the service let through, with `run` or `replay`. The base is the one whose conversation starts with the most messages of the new one, and the latest of several, and `count` is as large as it can be. So:

- **A conversation that only grew** sends what was added to it.
- **One that was compacted or edited** sends everything from the first message that differs. This call kept only the first message of the one before:

```json
{"kind": "model", "key": "model/3", "name": null, "effect": null,
 "input": {"messages":{"base":{"key":"model/2","count":1,"sha256":"6aef83c3d51ebf8dbb14ceb6376602c5c6127a3b8fb67a58dfb368212d42526d"},"new":[{"role":"user","parts":[{"type":"text","text":"Summary so far: the notes say \"buy milk\"."}]}],"sha256":"6f16038bd10bd0bfe18439592f9aa7d5863635607e71ff49ea547a9021721d67"},"params":[["max-tokens","1024"]],"meta":[]},
 "input_sha256": "36c78ae1f2dea19ed8beb285e41594dba9dce2bc27afb5c71dfc96c689ab7b0d"}
```

- **Conversations that take turns**, as when a hook asks a model for a summary between the driver's calls, each build on their own last call, up to four of them.
- **A call that has no message in common** with any of the four has the base `null`, or, when its `system` or `tools` are those of the latest of them, that call with `count` 0.
- **The first call after the hook was started again** has the base `null`: at the start of a run, on `aw --resume`, after a failure, or when its settings changed. It sends everything once.
- **A call that is asked again** under [the same key](#keys), after an answer that failed or was cut short, may name its own key as its base. That means the conversation the service has for that key now. Take what the base names before you replace it.

A message is written as in `conversation.jsonl`, with two differences. Images are [inline](#post-v1callsend). And a `tool-result` has no `status`: that is text for the user which the model never sees, and that of a replayed result says `replayed`, so with it a rerun would never have the conversation of the first run. The `output` of a tool call keeps its `status`.

#### Results the service has

A tool's result reached the service in the `end` of its call, so a `tool-result` in `new` names it instead of repeating it: `{"type":"tool-result","call-id":"toolu_01","stored":"toolu_01"}` stands for the `output` stored for the tool call with the key `stored`, without its `status`. When a call's id [came again](#keys), `stored` is a key such as `toolu_01#2`, and `call-id` still `toolu_01`.

A `tool-result` is written out, with `content`, `is-error` and `ext` when that is not empty, when the service has no such output: a hook changed the result after the journal stored it, the outcome was `unknown`, or `record` leaves tool calls out.

The component does not ask whether the service still has a base or an output. Keep every model call you let through usable as a base, not only the latest, and every output, for as long as the run may go on, and [refuse](#refusing-a-call) a call that names one you do not have: there is no way to ask for the whole request.

#### The chain

`sha256` in `messages` and in `base` is a chain of hashes, so that both sides can tell cheaply that they mean the same messages:

- Over no messages it is 32 zero bytes.
- With each message it is the SHA-256 of 64 bytes: the chain before the message, and the SHA-256 of the message's bytes as they stand in `new`.

Both are raw bytes while you calculate, and the result is written in lowercase hex. A message has no white space outside its strings and its fields in the order shown here, so the same message always has the same bytes, whichever call it came in. For the first call above, whose conversation is one message:

```sh
message='{"role":"user","parts":[{"type":"text","text":"what do my notes say?"}]}'
{ head -c 32 /dev/zero; printf '%s' "$message" | openssl dgst -sha256 -binary; } | openssl dgst -sha256
```

So a service keeps, for each model call, the chain after each message. On `begin` it checks that the chain after `count` messages of the call `base` names is `base.sha256`, goes on from there over the bytes of each message in `new`, and checks that it ends at `messages.sha256`. What does not match it refuses with `409`.

#### What to store

To be able to say what the model was asked, store each `input` as it came. A call's conversation is then the first `count` messages of its base, which are found in the same way, and its own `new`, with the stored outputs in place of the references. Its `system` and `tools` are those of the base where it has none. Since a call that is asked again replaces its earlier attempt, while another call may have built on that, resolve a base when the call begins, not later: the example keeps for each call its `system`, its `tools` and a list of its messages, and lets the calls share them.

### `POST /v1/calls/end`

Gives the service the output of a call that finished. For the model call above:

```json
{"kind": "model", "key": "model/1",
 "output": [{"type": "text-delta", "text": "Let me look."},
            {"type": "tool-call", "id": "toolu_01", "name": "read_file", "arguments": "{\"path\":\"notes.txt\"}"},
            {"type": "usage", "input-tokens": 412, "output-tokens": 38, "cache-read-tokens": null,
             "cache-write-tokens": null, "model": "claude-opus-5-5", "cost-usd": null, "reasoning-tokens": null},
            {"type": "stop", "reason": "tool-use"}]}
```

For the tool call:

```json
{"kind": "tool", "key": "toolu_01",
 "output": {"call-id": "toolu_01", "content": [{"type": "text", "text": "buy milk"}],
            "is-error": false, "status": null}}
```

Answer `204`, or any `2xx`, once the output is stored, and not before: aw acts on the result as soon as it has the answer. The body of the answer is not read.

**The first output stays.** When a call already has an output, answer the same one with success, since `end` can [come again](#order), and refuse a different one with `409`. Refuse any `end` for a call you answered `unknown` with `409` too: the model was already told that nobody knows how it ended. Such an `end` comes from [another attempt](#two-attempts-at-once) of the run.

The output of a tool call is its `tool-result`, with `ext` when that is not empty. A call that failed is stored too, as the failed result the model is told. The output of a model call is the list of its events, in order:

| `type` | Fields |
|---|---|
| `text-delta`, `thinking-delta` | `text` |
| `tool-call` | `id`, `name`, `arguments` (JSON text) |
| `usage` | `input-tokens`, `output-tokens`, `cache-read-tokens`, `cache-write-tokens`, `model`, `cost-usd`, `reasoning-tokens`, and `ext` when not empty |
| `stop` | `reason`: `"end-turn"`, `"tool-use"`, `"max-tokens"`, `"refusal"` or `{"other": "…"}` |
| `thinking-signature` | `signature` |
| `redacted-thinking` | `data` |
| `custom` | `custom-type`, `data` (JSON text) |

Images and other binary content, in an input or an output, are `{"type": "blob", "mime": "image/png", "data": "<base64>"}`.

Give `output` back exactly as it came. aw reads it strictly: an output with an event, part or field it does not know, or a model output without a `stop`, fails the call rather than being used in part.

### `GET /v1/history`

Asks for the conversation before this run. It has no body; the token says which run is asking. The answer is any `2xx` status with the messages, oldest first:

```json
{"messages": [
  {"role": "user", "parts": [{"type": "text", "text": "what do my notes say?"}]},
  {"role": "assistant", "parts": [
    {"type": "text", "text": "Let me look."},
    {"type": "tool-call", "id": "toolu_01", "name": "read_file", "arguments": "{\"path\":\"notes.txt\"}"}]},
  {"role": "tool", "parts": [
    {"type": "tool-result", "call-id": "toolu_01", "content": [{"type": "text", "text": "buy milk"}], "is-error": false}]},
  {"role": "assistant", "parts": [{"type": "text", "text": "They say to buy milk."}]}]}
```

A message is written as in the `messages` of a model call: as in [`conversation.jsonl`](06-wit-interfaces.md#session-files), but with the bytes of a blob in it. A `tool-result` may have its `status`, which the model is not told. `{"messages": []}` says that nothing came before.

Other fields beside `messages` are ignored. The messages themselves are read strictly: a role, part or field in them that aw does not know refuses the whole history. Any other status refuses it too, with an `error` as [for a call](#refusing-a-call). The request is not sent again, and without its history the turn fails before the model is asked:

```text
the journal at https://journal.example/aw did not give the history: it answered HTTP 409: …
the history the journal at https://journal.example/aw gave cannot be read by this aw: unknown variant `video`, …
```

What a service has to get right:

- **The history of a run is the conversation before that run**, and never has the run's own messages: aw adds those itself, in every request.
- **It stays the same while the run lasts, and when the run is started again.** The messages are part of the `input` of each model call, so with another history a rerun asks for something else. aw asks again when a killed run is restarted, and when the hook is started anew within a session. Fix the history when it is first asked for, also if the run before it goes on afterwards.
- **Each tool call has its result**, or the model's provider may refuse the conversation. When the run before ended during its tool calls, close the unfinished ones yourself, since only the service knows which of them began. Give each a `tool-result` with `"is-error": true` and one of these texts:
  - for a call that began, "This call was cut off before its result was stored. It may have taken effect. Check before you try it again." The model is told the same after an `unknown`.
  - for a call that never began, "not run: the session ended before this call finished". Say so only of a run whose hook records its tool calls: with `record = ["model"]` you see no `begin` of any tool, so use the first text.

  If the last assistant message still has tool calls without results, aw closes them in its requests, all with the first text, since each of them may have run.
- **A long history is yours to shorten.** aw does not compact it, and sends it whole with every request to the model, so one that has outgrown the model's context fails each of them. When you shorten it, by leaving out old messages or putting a summary in their place, keep each tool call together with its result, or leave out both. The shortened history is then the one that stays the same for the run: shorten it before you first give it out, not again while the run lasts.

Which run has which history is up to the service: the protocol says nothing about how runs belong together.

### How large a body can get

What crosses, and how often:

| What | Crosses |
|---|---|
| `params` and `meta` | with each model call |
| `system` and `tools` | once, and again when they change |
| what the user wrote, with its images | once, in the `new` of the first call that has it |
| the result of a tool call, with its images | once, in its `end` |
| the answer of a model | twice: as events in its `end`, and as a message in the next call's `new`, since the driver decides what message it makes of the events |

A hook that was [started again](#what-is-new-in-a-model-call) sends the messages, `system` and `tools` once more, and one that compacted or edited those from the change on. The results the service has stay references. So a `begin` does not grow with the run, but one body can still be large: it holds a whole tool result, or a long conversation after a restart, with every image inline as base64. Allow for many megabytes, also in a proxy in front of the service. aw sets no limit of its own but the hook's memory, which holds a body several times over.

A `begin` refused as too large stops the run before the call. An `end` refused as too large comes too late for that: the call was made, but its result cannot be used, so the run cannot go on. For a tool call the journal then counts as lost, as after any `end` that [cannot be stored](#order). A restarted run meets the same limit, or an `unknown` call, so take what a `begin` let through.

## Keys

Keys are the same each time the same run is started.

- A model call is `model/<n>`: its position in the session, from 1. A position is used up once its answer is replayed or its first `end` is sent, also if no acknowledgement comes: the service may have stored it. When a model call fails or is cut short before that, the next one has the same key, and may have another input.
- A tool call has the `id` the model gave it, which a replayed answer repeats. When an id comes again in a session, the second call is `<id>#2`, the third `<id>#3`, and so on. Only when aw ends or the component fails before a call is over does the next call with that id in the same session have the same key again.

Since model calls count from 1 in every session, two runs need two tokens. That goes for a run that carries a conversation on as well: it is a new run, whose first model call is `model/1`.

## The hash of an input

`input_sha256` is the SHA-256, in lowercase hex, of the bytes of the value of `input` as they stand in the body: from its opening `{` to its closing `}`, nothing around it. The component writes no white space between the parts of an input and keeps the fields in the order shown above, so the same input always has the same hash; `arguments` keep the white space the model wrote.

To check it, hash the bytes you received. A JSON library that parses `input` and writes it again may change them. For the tool call above:

```sh
printf '%s' '{"id":"toolu_01","name":"read_file","arguments":{"path":"notes.txt"}}' | sha256sum
```

An equal hash means an equal input. For a tool call, the input is the same in every run that asks for the same. For a model call, a different hash does not mean that a rerun asks for something else: it covers `messages` as they were split, so it depends on where the base was, and it changes with the system prompt, the tools and the parameters. Compare a model call by [the hash of its conversation](#comparing-a-rerun).

## Order

- **Nothing acts on a result that is not stored.** A tool's result reaches the model only after `end` was acknowledged. So does the rest of a model's answer from its first tool call on, or its end when it has none, so no tool call is made that the journal does not have. The text and thinking before that are shown as they arrive.
- **`begin` is sent once.** When it fails, or is not answered within the hook's `timeout_ms`, the call does not run.
- **`end` is sent again** with the same body when it is not acknowledged: after 50 ms, then after twice as long each time, up to a second, until `timeout_ms` has passed in all. A `409` is not asked again: it says that this output will never be taken. One try waits for at most a third of `timeout_ms` (10 seconds by default), so one that hangs is followed by another; a service that needs longer than that to store a large output needs a higher `timeout_ms`. The same `end` may therefore come twice, even while the first is still being handled, and the second has to succeed as well.
- **An `end` that is refused or never acknowledged** stops the run. After a model call, its answer is replaced by an error, which ends the turn. After a tool call, the result is not used and the component refuses every later call of the session.
- **A tool call must not go missing.** When the component itself fails while a tool call runs, for example over its memory limit, or aw is killed and the session is carried on with `aw --resume`, every later call of the session is refused in the same way. Start the run again instead.
- **An answer that failed or was cut short is never stored.** `end` comes for a model call only when the model finished its answer. What such an answer said before its first tool call is shown, and the rest is dropped, so no tool call of an answer the journal does not have is ever made.
- **A call the user interrupts** with Ctrl-C sends no `end`. For the service it began and has no output, as when aw was killed.
- **Tool calls may overlap.** aw's default driver makes one call at a time, but another driver may start several at once, so an `end` need not follow its own `begin`.

## What the service decides

| The call | Answer |
|---|---|
| never began | `run`, and note that it began |
| has an output, and asks for the same | `replay` |
| has an output, and asks for something else | refuse |
| began, but has no output | see below |

A call that began and has no output was under way when the run ended. Whether it did its work is not known, and what is safe depends on the call:

| The call | Answer | Why |
|---|---|---|
| a model call | `run`, whatever its input | Asking again changes nothing. |
| a tool call, `pure` | `run` | It only reads. |
| a tool call, `idempotent` | `run`, unless another tool call of the run had its output stored after this one first began; then `unknown` | Repeating it alone is harmless. But if calls ran at the same time, another may have done its work after this one: writing a whole file again would undo an edit that was made after it. |
| a tool call, `once` or anything else | `unknown` | It may have sent the message or run the command. The model is told so, and can look. |

For an `idempotent` call, what counts is when the other output was stored, not when that call began: a call that began first may still have ended last. So keep the order of both, the first `begin` of each call and the outputs. Outputs of model calls do not count, since a model call changes nothing.

### Two attempts at once

A run may be started again while its first attempt still lives: on another machine, after a connection was lost, or because an `end` was still on its way when aw was killed. Both then use the same keys. The rule that [the first output stays](#post-v1callsend) keeps the journal consistent: what one attempt acted on never changes under it. The attempt whose `end` is refused with `409` stops at once, without having used the result. That is right for an attempt that was replaced: its call is recorded with another output, or as `unknown`, and going on would leave the journal and the run in disagreement.

A service can also shut the old attempt out: give each attempt a token of its own for the same run, and refuse the old token with `401` once the new one is in use. The old attempt's next `begin` or `end` then stops it.

Neither stops a tool that is already running. The journal can refuse the call's result, but not take back what the call does. So whoever restarts a run elsewhere has to end the old process first.

### Comparing a rerun

A rerun reaches the same calls only if it asks for the same things. A service that replays without looking would answer a new question with an old answer, so compare before you replay:

- **For a tool call**, the `name` and the `arguments`, also when the first one has no output.
- **For a model call**, `input.messages.sha256`: it is equal exactly when the conversation is, with the tool calls and results in it, however each of the two was split into a base and new messages. Do not compare `input_sha256` or `messages` itself.
- **Allow the rest of a model call to differ**: `system`, `tools`, `params` and `meta`. Compare `system` and `tools` with those of the base in place, not as they were sent. When you replay a call that has others than you stored, store the new ones too: the next calls [leave them out](#what-is-new-in-a-model-call) when they are the same as this time. A system prompt can hold the date, or come from a file that the run itself has edited since. The stored answer still belongs to the conversation; log the difference and replay it.

### Refusing a call

Answer with any status that is not `2xx`, and say why in the body:

```json
{"error": "this run asks for something else than the recorded one: the conversation of call model/1 differs"}
```

The user sees the status and the text, and for a tool call the model does too, so name the call. The call does not run. A refused model call ends the turn, and with it an `aw -p` run. After a refused tool call the component refuses every later call of the session without asking the service, so the run stops there as well.

The example answers `401` without a token, `400` for a body or an `input` it cannot read and for a wrong `input_sha256`, `409` for a rerun that differs, for a conversation whose base, chain or references do not match what it has, and for an `end` whose call never began, has another output or was answered `unknown`, and `500` when it cannot write. An `input` you cannot parse cannot be compared either, so refuse it: JSON may be well formed and still hold a number such as `1e999` that your library does not take.

## What makes a run repeatable

- **The same prompt and the same token**, or a new token that the service takes for the same run. With `history`, also the same history. Do not change `url` or `token` while a session runs: its model calls name results that only the first service has.
- **The same version of aw and of `aw-journal`.** Another version may write an input in another way, or not know a part of a stored output.
- **The same tools and model hooks.** The stored calls stand for what those hooks did.
- **The workspace as the run left it.** The journal replays results, not their effects: a replayed `write_file` writes nothing. On the machine where the run was killed the files are still there. Whoever restarts a run elsewhere brings back the files that match the stored calls.

The system prompt and the date may differ. An answer that was not stored is asked for again, and the model may answer differently; from there the run goes its own way.

## The example service

[`examples/journal-service.rs`](../examples/journal-service.rs) is a complete service in one file. It uses the standard library, `serde`, `serde_json` and `sha2`, and makes every decision on this page. aw's own tests kill agents and start them again with it. It keeps each run in a file named after the hash of its token, and writes every record to disk before it answers, so killing the service loses nothing it has acknowledged. The file has what was sent, so it grows with what is new. `GET /requests/model/3`, with the run's token, answers with the whole request of the call `model/3`, put together again: that is the example's own, not part of the protocol.

Its rule for the history is in the token. A token that ends in `.` and a number above 1 names a run that carries on the run before it: `trip.2` carries on `trip.1`, and `trip.3` both, since the model calls of `trip.2` have its history in them. Any other token starts a new conversation, with an empty history. This is a choice of the example, not of the protocol. The history is what the last model call of the run before was asked, its stored answer, and a result for each tool call of that answer: the stored one, or else one of the [two texts](#get-v1history) for an unfinished call. It is kept with the new run when that first asks, so it no longer changes. A few things follow:

- Every run of a conversation needs `history = true`. One without it starts over, and so do those after it.
- Every run needs its tool calls recorded, as by default. Of one with `record = ["model"]` the example would say that an unfinished call never ran.
- Let a run end before you start the next. If it was cut off, the next one carries on from what was stored.
- A run whose predecessor has no model call is answered `409`, since a number too high is more likely a mistake than a new conversation.
- The example does not tell the agent's own model calls from those another hook makes, such as the summary of `aw-context-compact`. If the last call of a run is one of these, the next run carries on from that.
- It never shortens a history, so a conversation can outgrow the model's context.

It is an example, not a product: any token starts a run, nothing is ever deleted, and it speaks plain `http`, so keep it on this machine. Before other people can reach a service, it has to know which tokens it gave out.

Start it with a directory to keep the runs in, and the address to listen on:

```sh
cargo run -p aw-test --bin journal-service -- ~/journal 127.0.0.1:7071
```

[`examples/journal.toml`](../examples/journal.toml) is an agent that uses it:

```sh
make guest
export ANTHROPIC_API_KEY=...
export JOURNAL_TOKEN=$(uuidgen)
aw -m examples/journal.toml -p "tidy up my notes" --approval allow-all
```

Kill aw while it works, run the last line again, and it carries on where it was.

[← How aw compares](09-comparisons.md) · [Back to contents](contents.md)
