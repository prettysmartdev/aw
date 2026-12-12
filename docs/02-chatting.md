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
? Allow read_file notes.txt?  [y] yes  [n] no  [a] always this session yes
● read_file notes.txt  ✓ 0.1s
The notes say **buy milk**.
```

- A dim spinner shows while the model has not answered yet.
- Answers stream as they arrive, with light Markdown: headings and **bold** emphasised, `code` highlighted, code blocks set off with a dim rule.
- Thinking is hidden and summarised as `thought for 6s`; set `show_thinking = true` in the output hook's config to see it dim.
- Each tool call is one line with a spinner while it runs, then `✓` and its duration, `✗` with the first lines of the failure, or `✗ refused` with the reason. A tool that says how it ended shows it before the duration, as the shell does: `● shell cargo test  ✗ exit 101 · 4.2s`. MCP tools show their server: `● github/search_issues is:open  ✓ 0.8s`.
- An error during a turn, such as the provider rejecting the key, is shown in place and the prompt returns.
- Hooks granted `status` lines keep them under the input while you type and under the spinner and the answer during a turn, such as usage and cost after each turn. They are not part of the scrollback and go away when the chat ends.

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

The default gate asks before every tool call. Answer with one key:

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

Ctrl-C while the agent works stops the turn: what was written so far is kept, tool calls the model had not started are dropped, and the prompt returns. A second Ctrl-C within two seconds exits aw with code 130.

When the chat ends, aw prints the session's id in one dim line. The session's state and log are under that id in the aw home (see [The aw home](07-command-reference.md#the-aw-home)).

## One prompt

```sh
aw run -p "summarise notes.txt"
echo "summarise notes.txt" | aw run
```

`-p`, or piped stdin, runs one prompt to completion and exits. Only the final answer goes to stdout, as plain text, so it can be piped on; tool lines go to stderr. A failed turn ends the run with exit code 1. Nobody is there to approve tool calls, so a call the gate would ask about fails with [AW0501](08-error-reference.md#aw0501); allow the tools the run needs in the gate's config instead.

[← Concepts](01-concepts.md) · [Back to contents](contents.md) · [Next: Manifests →](03-manifests.md)
