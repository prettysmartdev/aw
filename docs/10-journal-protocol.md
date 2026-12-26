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
 "input": {"system":["You are a helpful assistant."],"system_sha256":"0e66e5597254e63726a912a331317c7674ba0913bbe5fd3af2150521145aaf62","messages":{"base":null,"new":[{"role":"user","parts":[{"type":"text","text":"what do my notes say?"}]}],"sha256":"6aef83c3d51ebf8dbb14ceb6376602c5c6127a3b8fb67a58dfb368212d42526d"},"tools":[{"name":"read_file","description":"Reads a file.","input-schema":"{\"type\":\"object\"}","ext":[["aw.effect","\"pure\""]]}],"tools_sha256":"eab6eefb265d53148a1970c57170851fee0accca1714f20b225e7928f72f7733","params":[["max-tokens","1024"]],"meta":[]},
 "input_sha256": "0ed2bc0b14550a4cf043d59caf8293c95814a67b3937403270c2a8f5d5fadbd5"}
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
| `input` | For a tool call, its `id`, `name` and `arguments`: the JSON the model wrote, or a string with the text when that is not valid JSON. For a model call, [what is new in the request](#what-is-new-in-a-model-call), with the names of [`aw:hooks/types`](06-wit-interfaces.md): `system`, `messages`, `tools`, `params` and `meta`, and the hashes of `system` and `tools`. `input-schema` and the values in `params`, `meta` and `ext` are strings, also where they hold JSON. |
| `input_sha256` | The [hash of `input`](#the-hash-of-an-input). |

The answer is any `2xx` status with one of these bodies. Other fields are ignored.

| Answer | What aw does |
|---|---|
| `{"action": "run"}` | Makes the call. `end` follows if it finishes. |
| `{"action": "replay", "output": …}` | Does not make the call, and uses `output`: what `end` was given for this `kind` and `key`. |
| `{"action": "unknown"}` | For tool calls only. Does not make the call, and tells the model: "This call was cut off before its result was stored. It may have taken effect. Check before you try it again." No `end` follows, so note the answer and give the same one each time. |
| `{"action": "whole"}` | For model calls only: [you do not have](#asking-for-the-whole-call) something that the call leaves out. Sends the same call again with all of it. |

Any other status [refuses](#refusing-a-call) the call.

### What is new in a model call

Each model call has the whole conversation in it, with the system prompt and every tool. Sent as it is, all of that would cross again and again. A `begin` has only what you do not have yet, and names the rest by its hash. In `input.messages`:

| Field | Holds |
|---|---|
| `base` | The beginning of the conversation, which you have from earlier calls or gave as the [history](#get-v1history): `count` messages, named by `sha256`. `null` when everything is in `new`. |
| `new` | The messages after those, in order. |
| `sha256` | The [chain](#the-chain) over all messages, those of `base` and the new ones. It names the whole conversation. |

`system_sha256` and `tools_sha256` are always there: the SHA-256, in lowercase hex, of `system` and of `tools`, over their bytes as they stand in a body that has them. `system` and `tools` themselves are there only while you have not had that value, each for itself. `params` and `meta` are always whole.

The call above is the first of its run, so everything is in it. The next one, after the tool call, adds the model's answer and the tool's result, with the same system prompt and tools:

```json
{"kind": "model", "key": "model/2", "name": null, "effect": null,
 "input": {"system_sha256":"0e66e5597254e63726a912a331317c7674ba0913bbe5fd3af2150521145aaf62","messages":{"base":{"count":1,"sha256":"6aef83c3d51ebf8dbb14ceb6376602c5c6127a3b8fb67a58dfb368212d42526d"},"new":[{"role":"assistant","parts":[{"type":"text","text":"Let me look."},{"type":"tool-call","id":"toolu_01","name":"read_file","arguments":"{\"path\":\"notes.txt\"}"}]},{"role":"tool","parts":[{"type":"tool-result","call-id":"toolu_01","stored":"toolu_01"}]}],"sha256":"cc237fe3ffcab1c8c83c4a3eb67fbc23088f7154ce335caec8e567c60781b2f3"},"tools_sha256":"eab6eefb265d53148a1970c57170851fee0accca1714f20b225e7928f72f7733","params":[["max-tokens","1024"]],"meta":[]},
 "input_sha256": "5ff7c31be9903f51fb7b69ffbdc3bc3be0627c7d83d5657cc921756cdcd5845f"}
```

The component leaves out only what was in a model call that this instance of the hook sent and you let through, with `run` or `replay`, or in the history you gave it. Its base is the longest beginning that the conversation shares with one of those calls or the history, and it does not say which: `base.sha256` names the messages, not a call. So:

- **A conversation that only grew** sends what was added to it.
- **One that was compacted or edited** sends everything from the first message that differs. This call kept only the first message of the one before:

```json
{"kind": "model", "key": "model/3", "name": null, "effect": null,
 "input": {"system_sha256":"0e66e5597254e63726a912a331317c7674ba0913bbe5fd3af2150521145aaf62","messages":{"base":{"count":1,"sha256":"6aef83c3d51ebf8dbb14ceb6376602c5c6127a3b8fb67a58dfb368212d42526d"},"new":[{"role":"user","parts":[{"type":"text","text":"Summary so far: the notes say \"buy milk\"."}]}],"sha256":"6f16038bd10bd0bfe18439592f9aa7d5863635607e71ff49ea547a9021721d67"},"tools_sha256":"eab6eefb265d53148a1970c57170851fee0accca1714f20b225e7928f72f7733","params":[["max-tokens","1024"]],"meta":[]},
 "input_sha256": "341931628a7b0536eed547df0fe56dff1b475cde79172dad458ec79d5d0f3c4a"}
```

- **A run that carries on a conversation** builds on the [history](#get-v1history) you gave it from its first call on. The history stays something to build on, however many calls came since.
- **Conversations that take turns**, as when a hook asks a model for a summary between the driver's calls, each build on their own messages. The component remembers the last four conversations, and the last four values of `system` and of `tools`; what is older is sent again.
- **The first call after the hook was started again** has everything in it: at the start of a run, on `aw --resume`, after a failure, or when its settings changed. With `history = true` the hook asks for the history again before that call and builds on it, so the call has everything but the history.
- **A call that is asked again** under [the same key](#keys), after an answer that failed or was cut short, may ask something else, and the calls after it may still build on what it asked the first time.

A message is written as in [`conversation.jsonl`](06-wit-interfaces.md#session-files), with two differences. Images are [inline](#post-v1callsend). And a `tool-result` has no `status`: that is text for the user which the model never sees, and that of a replayed result says `replayed`, so with it a rerun would never have the conversation of the first run. The `output` of a tool call keeps its `status`.

The parts that only some models and hooks use are written like this:

| Part | Written as |
|---|---|
| thinking | `{"type":"thinking","text":"…","signature":"…"}`, with `"signature":null` when the provider gave none |
| redacted thinking | `{"type":"redacted-thinking","data":"…"}` |
| custom data | `{"type":"custom","custom-type":"…","data":"…"}`; `data` is a string that holds JSON |

#### Results the service has

A tool's result reached the service in the `end` of its call, so a `tool-result` in `new` names it instead of repeating it: `{"type":"tool-result","call-id":"toolu_01","stored":"toolu_01"}` stands for the `output` stored for the tool call with the key `stored`, without its `status`. When a call's id [came again](#keys), `stored` can be a key such as `toolu_01#2`, while `call-id` is still `toolu_01`. When several calls with one id had an equal result, `stored` is the first of them, so a rerun writes the same message.

One case with repeated ids is a known limit. A hook changed the result of a call, so its message was written out, and a later call with the same id returned exactly the changed text. A hook that was [started again](#what-is-new-in-a-model-call) after that finds the text among the stored results and writes the older message as a reference to the later call, where the hook that saw both wrote the content. The two conversations then have different hashes, so a rerun can be refused.

A `tool-result` is written out, with `content`, `is-error` and `ext` when that is not empty, when the service has no such output: a hook changed the result after the journal stored it, the outcome was `unknown`, `record` leaves tool calls out, or the session had another `url` or `token` when the result was stored. So is a result in the [history](#get-v1history), which is not an output of this run: where a message of the history has to be sent, it has its content, also when a call of this run had the same id and the same result. The result of that call is then written out too, wherever it stands.

Keep every output for as long as the run may go on: [refuse](#refusing-a-call) a call that names one you do not have, for sending it whole would name it again.

#### Asking for the whole call

When you do not have the `base`, or a `system` or `tools` that is not in the body, answer `{"action": "whole"}`. A `base` whose `count` is not the number of messages its `sha256` names is one you do not have. The component then sends the `begin` once more: with the same key and the same `messages.sha256`, the `base` `null`, every message in `new`, and `system` and `tools`. Results you have are still only named, and messages of the [history](#get-v1history) have the bytes you gave them in. Decide that one as if it had been the first.

So you may drop messages, `system` and `tools` at any time, for example when they were only in memory and the service was started again, or to stay below a size. There is no time you have to keep them for: each costs one whole call when it is needed again.

A call that had everything in it already must not be answered with `whole`: it fails, as if you had [refused](#refusing-a-call) it.

#### The chain

`sha256` in `messages` and in `base` is a chain of hashes, so that both sides can tell cheaply that they mean the same messages:

- Over no messages it is 32 zero bytes.
- With each message it is the SHA-256 of 64 bytes: the chain before the message, and the SHA-256 of the message's bytes as they stand in `new`, or, for a message of the [history](#get-v1history), as they stood in your answer.

Both are raw bytes while you calculate, and the result is written in lowercase hex. A message has no white space outside its strings and its fields in the order shown here, but for those of the history, which come back as you wrote them. So the same message always has the same bytes, whichever call it came in. For the first call above, whose conversation is one message:

```sh
message='{"role":"user","parts":[{"type":"text","text":"what do my notes say?"}]}'
{ head -c 32 /dev/zero; printf '%s' "$message" | openssl dgst -sha256 -binary; } | openssl dgst -sha256
```

On `begin`, look for the messages that `base.sha256` names, go on from that value over the bytes of each message in `new`, and check that you come to `messages.sha256`. A call that does not is wrong in itself, so [refuse](#refusing-a-call) it, like one whose `system` or `tools` does not have the hash beside it. A service makes its checks of a model call [in a fixed order](#refusing-a-call).

#### What to store

Keep each message once, under the chain after it, with the chain before it, and those of the [history](#get-v1history) in the same way. That is a tree of all conversations of the run: from the chain after its last message, a conversation is read back to its beginning, with the stored outputs in place of the references. Keep each `system` and `tools` once, under its hash. For a model call, keep the three names it was asked with, `messages.sha256`, `system_sha256` and `tools_sha256`, and its `params` and `meta`. Until it has an output, keep them for each conversation the call was asked with: [its `end` says](#post-v1callsend) which one it answers, and from then on that is the one the call is recorded with.

What is kept under such a name never changes, so nothing in the tree is ever replaced, also when a key is given out again for another conversation. Add what came with every call you answer with `run` or `replay`: the next ones leave it out.

### `POST /v1/calls/end`

Gives the service the output of a call that finished. For the model call above:

```json
{"kind": "model", "key": "model/1",
 "messages_sha256": "6aef83c3d51ebf8dbb14ceb6376602c5c6127a3b8fb67a58dfb368212d42526d",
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

Answer `204`, or any `2xx`, once the output is stored, and not before (but for [one exception](#answering-before-the-output-is-stored)): aw acts on the result as soon as it has the answer. The body of the answer is not read.

**The `end` of a model call names the conversation it answers**, in `messages_sha256`: the `messages.sha256` of its `begin`. The `end` of a tool call has no such field. Store the output with that conversation, also when another `begin` with the same key came later. A `begin` can arrive late, after aw gave up on it and asked something else, and two runs can share a token by mistake, so the last one to arrive is not always the one that went on. Refuse an `end` with `409` when the call was never asked with that conversation, but not because another was asked since: that would stop a healthy run.

**The first output stays.** When a call already has an output, answer the same one with success, since `end` can [come again](#order), and refuse a different one with `409`. You may tell the two apart by their bytes: an `end` that is sent again has the same body. For a model call, that body includes `messages_sha256`: the same bytes for another conversation are another output. Refuse any `end` for a call you answered `unknown` with `409` too: the model was already told that nobody knows how it ended. Such an `end` comes from [another attempt](#two-attempts-at-once) of the run.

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

#### Answering before the output is stored

You store an output before you answer its `end`, with one exception. You may answer the `end` of a tool call before its output is stored, for example while a snapshot is being pushed, if you give each attempt [a token of its own](#two-attempts-at-once) and keep to all of this:

- Until the output is stored, hold the answer to any `end` of a model call and to any `begin` of a tool call that is not `pure`. Answer the rest at once, also a `begin` of a model call that names the output in `stored`: you have it, though not yet on disk.
- Store outputs in the order you answered them, and nothing that came later before them.
- If storing fails, or the service stops first, that attempt is over: note each attempt on disk before you first answer it, and refuse every later request with its token with `401`, also after the service was started again.
- The run is finished only when everything is stored, not when aw ends.

Set the hook's `timeout_ms` above the longest time storing can take: the answers you hold count against it.

### `GET /v1/history`

Asks for the conversation before this run. It has no body; the token says which run is asking. The answer is any `2xx` status with the messages, oldest first:

```json
{"messages": [
  {"role":"user","parts":[{"type":"text","text":"what do my notes say?"}]},
  {"role":"assistant","parts":[{"type":"text","text":"Let me look."},{"type":"tool-call","id":"toolu_01","name":"read_file","arguments":"{\"path\":\"notes.txt\"}"}]},
  {"role":"tool","parts":[{"type":"tool-result","call-id":"toolu_01","content":[{"type":"text","text":"buy milk"}],"is-error":false}]},
  {"role":"assistant","parts":[{"type":"text","text":"They say to buy milk."}]}
]}
```

A message is written as in the `messages` of a model call: as in [`conversation.jsonl`](06-wit-interfaces.md#session-files), but with the bytes of a blob in it. A `tool-result` always has its content, not the name of [a stored result](#results-the-service-has), and may have its `status`, which the model is not told. The order of the fields and the white space are yours. `{"messages": []}` says that nothing came before.

aw does not send the history back. The first model call of the run names it as its [base](#what-is-new-in-a-model-call) and has only the new prompt in `new`:

```json
{"kind": "model", "key": "model/1", "name": null, "effect": null,
 "input": {"system":["You are a helpful assistant."],"system_sha256":"0e66e5597254e63726a912a331317c7674ba0913bbe5fd3af2150521145aaf62","messages":{"base":{"count":4,"sha256":"ad46da2590a95e782b785a0b3ca5cff92d98c446b51a23ca6c6be55cb3b5d027"},"new":[{"role":"user","parts":[{"type":"text","text":"Is the shop still open?"}]}],"sha256":"225b71e5f431d85126b25e72e54c6a132f4c315964c7234d874311274cbfaa08"},"tools":[{"name":"read_file","description":"Reads a file.","input-schema":"{\"type\":\"object\"}","ext":[["aw.effect","\"pure\""]]}],"tools_sha256":"eab6eefb265d53148a1970c57170851fee0accca1714f20b225e7928f72f7733","params":[["max-tokens","1024"]],"meta":[]},
 "input_sha256": "551f58252aebeab7542f159931012ba2f3d418e76e508cf3c99cc6ea72e69d96"}
```

**Hash the history exactly as you sent it.** `count` and `sha256` name the first messages of your answer, and the [chain](#the-chain) goes over the bytes of each of them as they stood there: from its opening `{` to its closing `}`, whatever their form. So calculate it from the text you sent, not from messages you parsed and wrote again, and keep the messages where you keep those of the model calls. If you do not have them there, answer [`whole`](#asking-for-the-whole-call) as for any other base, and they come back in the same bytes.

Other fields beside `messages` are ignored. The messages themselves are read strictly: a role, part or field in them that aw does not know refuses the whole history. Any other status refuses it too, with an `error` as [for a call](#refusing-a-call). The request is not sent again, and without its history the turn fails before the model is asked:

```text
the journal at https://journal.example/aw did not give the history: it answered HTTP 409: …
the history the journal at https://journal.example/aw gave cannot be read by this aw: unknown variant `video`, …
```

What a service has to get right:

- **The history of a run is the conversation before that run**, and never has the run's own messages: aw adds those itself, in every request.
- **It ends where the run did**, not with the last `begin` to arrive. One that aw gave up on can come after that of the call that went on, under the same key or an earlier one. Its conversation is only the beginning of the other: pass it over.
- **It stays the same, byte for byte, while the run lasts and when the run is started again**, also after the service was. The model calls name it by its bytes, so with another history a rerun asks for something else, and so it does with the same messages in other bytes. aw asks again when a killed run is restarted, and when the hook is started anew within a session. Fix the history when it is first asked for, also if the run before it goes on afterwards, and store what you answered instead of putting it together again.
- **Each tool call has its result**, or the model's provider may refuse the conversation. When the run before ended during its tool calls, close the unfinished ones yourself, since only the service knows which of them began. Give each a `tool-result` with `"is-error": true` and one of these texts:
  - for a call that began, "This call was cut off before its result was stored. It may have taken effect. Check before you try it again." The model is told the same after an `unknown`.
  - for a call that never began, "not run: the session ended before this call finished". Say so only of a run whose hook records its tool calls: with `record = ["model"]` you see no `begin` of any tool, so use the first text.

  The last answer's calls are those that began after that answer was stored. That matters when [an id came again](#keys): a call with the same id that began earlier belongs to an earlier answer. When the answer itself has an id twice, give its calls the results in the order they began.

  If the last assistant message still has tool calls without results, aw closes them in its requests, all with the first text, since each of them may have run. You did not give that message, so it is in the `new` of the first call.
- **A long history is yours to shorten.** aw does not compact it, and every request to the model has it whole, so one that has outgrown the model's context fails each of them. When you shorten it, by leaving out old messages or putting a summary in their place, keep each tool call together with its result, or leave out both. The shortened history is then the one that stays the same for the run: shorten it before you first give it out, not again while the run lasts.

Which run has which history is up to the service: the protocol says nothing about how runs belong together.

### How large a body can get

What crosses, and how often:

| What | Crosses |
|---|---|
| `params` and `meta` | with each model call |
| `system` and `tools` | once for each value |
| what the user wrote, with its images | once, in the `new` of the first call that has it |
| the result of a tool call, with its images | once, in its `end` |
| the history, with its images | once, in your answer; again each time the run or the hook is started, and when you ask for the whole call |
| the answer of a model | twice: as events in its `end`, and as a message in the next call's `new`, since the driver decides what message it makes of the events |

A hook that was [started again](#what-is-new-in-a-model-call) sends the messages after the history, `system` and `tools` once more. When you [ask for the whole call](#asking-for-the-whole-call) it sends the history too, and a hook that compacted or edited the messages sends them from the change on. The results the service has stay references. So a `begin` does not grow with the run, but one body can still be large: it holds a whole tool result, or a long conversation after a restart, with every image inline as base64. Allow for many megabytes, also in a proxy in front of the service. aw sets no limit of its own but the hook's memory, which holds a body several times over.

A `begin` refused as too large stops the run before the call. An `end` refused as too large comes too late for that: the call was made, but its result cannot be used, so the run cannot go on. For a tool call the journal then counts as lost, as after any `end` that [cannot be stored](#order). A restarted run meets the same limit, or an `unknown` call, so take what a `begin` let through.

## Keys

Keys are the same each time the same run is started.

- A model call is `model/<n>`: its position in the session, from 1. A position is used up once its answer is replayed or its first `end` is sent, also if no acknowledgement comes: the service may have stored it. When a model call fails or is cut short before that, the next one has the same key, and may have another input.
- A tool call has the `id` the model gave it, which a replayed answer repeats. When an id comes again in a session, the second call is `<id>#2`, the third `<id>#3`, and so on. A call has its key for good before its `begin` is sent, so no two calls of a session share one, also when the first was cut off.

Since model calls count from 1 in every session, two runs need two tokens. That goes for a run that carries a conversation on as well: it is a new run, whose first model call is `model/1`.

## The hash of an input

`input_sha256` is the SHA-256, in lowercase hex, of the bytes of the value of `input` as they stand in the body: from its opening `{` to its closing `}`, nothing around it. The component writes no white space between the parts of an input, but for what is in a message of the [history](#get-v1history), and keeps the fields in the order shown above, so the same input always has the same hash; `arguments` keep the white space the model wrote.

To check it, hash the bytes you received. A JSON library that parses `input` and writes it again may change them. For the tool call above:

```sh
printf '%s' '{"id":"toolu_01","name":"read_file","arguments":{"path":"notes.txt"}}' | sha256sum
```

An equal hash means an equal input. For a tool call, the input is the same in every run that asks for the same. For a model call, a different hash does not mean that a rerun asks for something else: it covers what was sent, so it depends on what was left out, and it changes with the system prompt, the tools and the parameters. Compare a model call by [the hash of its conversation](#comparing-a-rerun).

## Order

- **Nothing acts on a result that is not stored.** A tool's result reaches the model only after `end` was acknowledged. So does the rest of a model's answer from its first tool call on, or its end when it has none, so no tool call is made that the journal does not have. The text and thinking before that are shown as they arrive.
- **`begin` is sent once**, or twice when the first is answered with [`whole`](#asking-for-the-whole-call). It is not sent again after a failure: when it fails, or is not answered within the hook's `timeout_ms`, the call does not run.
- **`end` is sent again** with the same body when it is not acknowledged: after 50 ms, then after twice as long each time, up to a second, until `timeout_ms` has passed in all. After a `409` or a `401` it is not sent again: this output, or this token, will never be taken. One try waits for at most a third of `timeout_ms` (10 seconds by default), so one that hangs is followed by another; a service that needs longer than that to store a large output needs a higher `timeout_ms`. The same `end` may therefore come twice, even while the first is still being handled, and the second has to succeed as well.
- **An `end` that is refused or never acknowledged** stops the run. After a model call, its answer is replaced by an error, which ends the turn. After a tool call, the result is not used and the component refuses every later call of the session.
- **A tool call must not go missing.** The component notes in the session that a tool call is in flight before it sends the `begin`, and clears the note when the call is over: its result is stored and noted, its replayed result is noted, the answer was `unknown`, or the user interrupted it. When the session ends with that interruption, the component is not always told in time, so the note may stay. When the component itself fails in between, for example over its memory limit, or aw is killed and the session is carried on with `aw --resume`, every later call of the session is refused in the same way, without asking the service. That holds for a replayed call too, which writes the same notes. Start the run again instead.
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

Go by the `effect` you recorded, not by the one in the new `begin`: it is what the tool declared when the call may have done its work. The example takes it from the last `begin` of the call that it answered with `run`, which is the first one unless a `pure` or `idempotent` call was cut off and let through again.

For an `idempotent` call, what counts is when the other output was stored, not when that call began: a call that began first may still have ended last. So keep the order of both, the first `begin` of each call and the outputs. Outputs of model calls do not count, since a model call changes nothing.

### Two attempts at once

A run may be started again while its first attempt still lives: on another machine, after a connection was lost, or because an `end` was still on its way when aw was killed. Both then use the same keys. The rule that [the first output stays](#post-v1callsend) keeps the journal consistent: what one attempt acted on never changes under it. The attempt whose `end` is refused with `409` stops at once, without having used the result. That is right for an attempt that was replaced: its call is recorded with another output, or as `unknown`, and going on would leave the journal and the run in disagreement.

A service can also shut the old attempt out: give each attempt a token of its own for the same run, and refuse the old token with `401` once the new one is in use. The old attempt's next `begin` or `end` then stops it, at once.

Neither stops a tool that is already running. The journal can refuse the call's result, but not take back what the call does. So whoever restarts a run elsewhere has to end the old process first.

### Comparing a rerun

A rerun reaches the same calls only if it asks for the same things. A service that replays without looking would answer a new question with an old answer, so compare before you replay:

- **For a tool call**, the `name` and the `arguments`, also when the first one has no output.
- **For a model call**, `input.messages.sha256`, with that of the conversation [its output answers](#post-v1callsend): it is equal exactly when the conversation is, with the tool calls and results in it, however each of the two was split into a base and new messages. Do not compare `input_sha256` or `messages` itself.
- **Allow the rest of a model call to differ**: `system`, `tools`, `params` and `meta`. Compare the first two by `system_sha256` and `tools_sha256`. A system prompt can hold the date, or come from a file that the run itself has edited since. The stored answer still belongs to the conversation; log the difference and replay it. The conversation itself can differ for that reason in one case: `aw-context-compact` above a hook whose system prompt changed since, such as `aw-context-system` with an `AGENTS.md` the run edited, measures the prompt too, so a rerun can compact at another point. Its calls then ask for something else, and are refused. The user [avoids it](03-manifests.md#restarting-a-killed-run) by the order of the two hooks.

### Refusing a call

Answer with any status that is not `2xx`, and say why in the body:

```json
{"error": "this run asks for something else than the recorded one: the conversation of call model/1 differs"}
```

The user sees the status and the text, and for a tool call the model does too, so name the call. The call does not run. A refused model call ends the turn, and with it an `aw -p` run. After a refused tool call the component refuses every later call of the session without asking the service, so the run stops there as well.

What to answer to a model call that does not fit what you have. Check in this order, and answer with the first that holds:

| The call | Answer |
|---|---|
| has a `system` or `tools` that is not what its hash says | `400` |
| builds on a `base`, or leaves out a `system` or `tools`, that you do not have | [`whole`](#asking-for-the-whole-call) |
| does not come to its `messages.sha256` | `400` |
| names a result in `stored` that you do not have | `409`, with the key |
| is a rerun that asks for something else | `409`, with the key |

So what is wrong in itself is never taken for a difference between two runs, and a call is compared only once all of it is there.

The example also answers `401` without a token, `400` for a body or an `input` it cannot read, for a wrong `input_sha256` and for the `end` of a model call without `messages_sha256`, `409` for an `end` whose call never began, was never asked with the conversation it names, has another output or was answered `unknown`, and `500` when it cannot write. An `input` you cannot parse cannot be compared either, so refuse it: JSON may be well formed and still hold a number such as `1e999` that your library does not take.

## What makes a run repeatable

- **The same prompt and the same token**, or a new token that the service takes for the same run. With `history`, also the same history, to the byte. A session that goes on with another `url` or `token`, as when it is resumed, is recorded there from then on: the first model call has the whole conversation, with the content of every result, and the keys count on from where they were. The calls before that are only in the first journal, so neither can restart the run.
- **The same version of aw and of `aw-journal`.** Another version may write an input in another way, or not know a part of a stored output.
- **The same tools and model hooks.** The stored calls stand for what those hooks did.
- **The workspace as the run left it.** The journal replays results, not their effects: a replayed `write_file` writes nothing. On the machine where the run was killed the files are still there. Whoever restarts a run elsewhere brings back the files that match the stored calls.

The system prompt and the date may differ, unless [compaction depends on them](#comparing-a-rerun). An answer that was not stored is asked for again, and the model may answer differently; from there the run goes its own way.

## The example service

[`examples/journal-service.rs`](../examples/journal-service.rs) is a complete service in one file. It uses the standard library, `serde`, `serde_json` and `sha2`, and makes every decision on this page. aw's own tests kill agents and start them again with it. It keeps each run in a file named after the hash of its token, and writes every record to disk before it answers, so killing the service loses nothing it has acknowledged. The file has what was sent, so it grows with what is new. In memory it has the messages, those of the history too, by their chain, and `system` and `tools` by their hash, which it reads from the file again when it starts. It forgets nothing, so it answers `whole` only for what it never had, as after its file was deleted. `GET /requests/model/3`, with the run's token, answers with the whole request of the call `model/3`, put together again: that is the example's own, not part of the protocol.

Its rule for the history is in the token. A token that ends in `.` and a number above 1 names a run that carries on the run before it: `trip.2` carries on `trip.1`, and `trip.3` both, since the model calls of `trip.2` have its history in them. Any other token starts a new conversation, with an empty history. This is a choice of the example, not of the protocol. The history is what the last model call of the run before was asked, its stored answer, and a result for each tool call of that answer: the stored one, or else one of the [two texts](#get-v1history) for an unfinished call. Of several calls with one id, it takes only those that began after the answer was stored, in the order they began. A last model call without an answer still counts, with what it was asked. But a `begin` can be left over, and the history would end too early with it. So for such a call the example takes the last `begin` to arrive whose conversation is not only the beginning of another that the run asked, under this or any other key, or of one that has an answer. A call that has nothing but leftovers is passed over. The history is written to the file of the new run when that first asks, and read from there afterwards, so it no longer changes by a byte. A few things follow:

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
