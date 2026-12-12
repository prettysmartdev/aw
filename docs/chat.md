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

Slash commands are handled by the input hook and never sent to the model. The default input hook, `aw-input-stdin`, has these:

| Command | Does |
|---|---|
| `/help` | Lists the commands. |
| `/quit` | Ends the chat. |

Any other `/word` is answered with `unknown command /word; /help lists the commands`. A line that only starts with `/`, such as `/etc/hosts: what is it?`, is a message. Tab completes the commands the input hook declares in its metadata (see [WIT interfaces](wit.md#metadata)), so an input hook with other commands gets them completed too. History keeps the last 1000 messages.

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
