# Chatting with an agent

`aw` (or `aw run`) in a terminal starts a chat with the manifest's agent. With aw's [default hooks](manifest.md#default-hooks), a manifest needs only a model and the tools it offers; [`examples/aw.toml`](../examples/aw.toml) is a coding assistant with Claude and file tools:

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
| Tab | Completes slash commands and file paths. |
| Ctrl-C | Clears the line; on an empty line, shows `Press Ctrl-C again to exit`, and a second Ctrl-C within two seconds exits. |
| Ctrl-D | Exits. |

Slash commands are never sent to the model. The input hook answers its own and sends the rest to the session's command registry, which routes each to whoever offers it. With the default hooks you have:

| Command | Comes from | Does |
|---|---|---|
| `/help` | the input hook | Lists every command, with its arguments and where it comes from. |
| `/quit` | the input hook | Ends the chat. |
| `/set [<hook>.<key> [<value>]]` | aw | Alone, lists the settings that may change now, their values and where each comes from. With a setting, changes it from the next turn; without a value, offers its values. |
| `/model [<id>]` | the model hook | Changes the model from the next turn. Alone, lists the models the provider offers, the current one marked, to pick with the arrow keys and Enter. |
| `/effort [<level>]` | the model hook | Changes how much the model thinks, from the next turn. |
| `/compact` | `aw-context-compact`, when you add it | Summarises older turns now. |

Other hooks add their own: a setting a component lets change during a session gets a command, and the command of an on-or-off setting typed alone switches it on, and typed again, off; and a component can offer commands of its own (see [Writing a hook](writing-hooks.md#settings-and-slash-commands)). `/help` lists what your manifest has. A change takes effect when the turn ends: the hook starts again with its new settings, keeping the conversation and what it remembers. If it cannot start again, it keeps running as it was and you are told why ([AW0227](errors.md#aw0227)).

```
› /model claude-sonnet-5-5
anthropic.model is now claude-sonnet-5-5, from the next turn
› /set anthropic.effort huge
error[AW0138]: setting `anthropic.effort` cannot be `huge`: it takes one of low, medium, high, xhigh, max
```

Values are typed as they are, never `{ env = "NAME" }`: a setting changed in the chat or by a flag never reads the environment ([AW0139](errors.md#aw0139)). Changes last for the session and are not written to the manifest. When two hooks offer a command of the same name, type it with the hook's name, such as `/compact:compact` for the `compact` hook's `/compact`.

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

When the chat ends, aw prints the session's id in one dim line. The session's state and log are under that id in the aw home (see [commands.md](commands.md#the-aw-home)).

## One prompt

```sh
aw run -p "summarise notes.txt"
echo "summarise notes.txt" | aw run
```

`-p`, or piped stdin, runs one prompt to completion and exits. Only the final answer goes to stdout, as plain text, so it can be piped on; tool lines go to stderr. A failed turn ends the run with exit code 1. Nobody is there to approve tool calls, so a call the gate would ask about fails with [AW0501](errors.md#aw0501); allow the tools the run needs in the gate's config instead.
