# Test case format

A case is a TOML file in the hook crate's `tests/` directory. Unknown fields are an error (`aw explain AW0125`).

| Field | Meaning |
|---|---|
| `kind` | The kind to test. The hook joins every kind its component exports; a case without `[[call]]` needs one, so name it when the component exports several. |
| `config` | The hook's `config`, as in a manifest. |
| `permissions` | The hook's grants, as in a manifest; `{cwd}` is a temporary directory holding `files`. |
| `limits` | The hook's limits, as in a manifest: `limits = { call_timeout_ms = 2000 }`. |
| `replies` | Text replies of the scripted model, one per completion. Ignored with `--record` or when `tests/<case>.transcript.json` exists. |
| `input` | Lines of user input, returned by `input.next` and read from the terminal. |
| `keys` | Keys the terminal reads: one character, `enter`, `escape`, `tab`, `up`, `down`, `left`, `right`, or a named key such as `page-up` or `f1`. |
| `files` | Files to create in the granted directory: `files = { "notes.txt" = "buy milk" }`. Paths are relative and stay inside it; an absolute path or `..` is AW0125. |
| `[[conversation]]` | Messages the conversation starts with: `role` (`user` or `assistant`) and `text`. |
| `[[tools]]` | Tools the next tools hook offers: `name`, `description`, `schema` (JSON text, default `{"type":"object"}`) and the `result` a call returns (default `ok`). |
| `[[call]]` | The calls to make, in order. Each sets exactly one key, below. |

## Calls

| Key | Value | Calls |
|---|---|---|
| `run` | `true` | `driver.run` |
| `next` | `true` | `input.next` |
| `prepare` | `{ prompt, system, tools }` | `context.prepare` with one user message; `tools = true` offers the case's tools |
| `complete` | `{ prompt, system, tools }` | `model.complete` |
| `models` | `true` | `model.models` |
| `list` | `true` | `tools.list` |
| `call` | `{ name, arguments }` | `tools.call`; `arguments` is JSON text |
| `check` | `{ name, arguments }` | `gate.check` |
| `ask` | `{ text, choices, default }` | `prompt.ask`; `choices = [["y", "yes"], ["n", "no"]]` |
| `render` | `{ text, usage }` | `output.render` of a text reply; `usage = { input, output, cache-read, cache-write, reasoning, model, provider, cost }`, every key optional, adds its usage before it stops |
| `notify` | `"session-start"`, `"session-end"`, `"turn-start"` or `"turn-end"` | `output.notify` |
| `notify-tool` | `{ name, arguments, result, error, status }` | `output.notify` of the call starting, then finishing |

## The record

```
call check {"call":{"id":"call-1","name":"run","arguments":"{\"command\":\"rm -rf /\"}"},"spec":null,"origin":null,"ext":[]}
log info: blocked `rm`
ok {"Deny":"`rm` is blocked"}
```

`call` lines are the case's calls, indented `>` lines the hook's calls to its neighbours and `<` lines their answers, `ok`, `error` or `failed:` the hook's answer. `log` lines are the hook's log records, `denied:` lines capabilities it was refused, `conversation` lines the whole conversation after a call that changed it, and `--- screen` is what it wrote to the terminal.
