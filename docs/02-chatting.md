# Chatting with an agent

`aw` (or `aw run`) in a terminal starts a chat with the manifest's agent. With aw's [default hooks](03-manifests.md#default-hooks), a manifest needs only a model and the tools it offers; [`examples/aw.toml`](../examples/aw.toml) is a coding assistant with Claude and file tools:

```sh
make build guest
export ANTHROPIC_API_KEY=...
target/debug/aw -m examples/aw.toml
```

The first run compiles each component, one spinner line per component, then a single `Ready` line. Later runs use the compiled cache and print nothing before the prompt.

### Starting with a message

`--message` hands the agent a task and leaves you in the chat:

```sh
aw --message "fix the failing test"
aw run work --message "/review this PR"
aw --message "$(cat task.md)"
```

The message shows as a line you sent (`› fix the failing test`) and its turn starts at once, with the usual approvals; when it ends, the prompt waits for your next message. It is read as if you had typed it at the prompt, so a [slash command](#typing) runs. If aw has something to ask first, such as whether to trust the manifest or the questions of the first run, you answer that and the message follows; it never answers a question. It is sent once: if aw stops before it is read, it is gone.

The argument after `--message` is always the message, also when it starts with `-`, as a Markdown list does: `aw --message "- fix the tests"`. The same goes for `-p`. Put other flags before it or after it, not between the two.

`--message` needs a terminal and goes with neither `-p` nor `-s`. To run one prompt without a chat, use [`-p`](#one-prompt).

### Working in more directories

An agent set up by `aw` or `aw init` with a yes to the question about files works in the directory aw starts in. `--add-dir` gives it more for one run:

```sh
aw --add-dir ../api --add-dir ../docs
```

The flag works on `aw` and `aw run`, also with `-p`, piped input and `-s`. A relative path starts in the directory aw was started in, and a directory that does not exist stops aw ([AW0404](08-error-reference.md#aw0404)). The agent sees each directory at its own path, the one `pwd` prints there; relative paths, and the programs the agent starts, still start in the current directory. The list is fixed while aw runs: only the command line sets it, and a resumed session has the directories you give when you resume it, not those it had before.

The manifest decides which hooks get the directories, and whether they may write there: those with an `fs` grant of `{add-dir}` ([`permissions` and `limits`](03-manifests.md#permissions-and-limits)). When no hook has one, aw says so and does not start ([AW0162](08-error-reference.md#aw0162)). A manifest made by an older aw needs the line that error shows. The flag never changes what the manifest grants by itself: `--add-dir .` leaves a read-only current directory read-only. A directory above or below it is one you name, though, so with `mode = "rw"` for `{add-dir}`, `--add-dir ..` lets the agent write everywhere under the parent, the current directory included.

### Keeping the agent's changes apart

An agent that may [edit its own manifest](03-manifests.md#edits-from-the-agent) writes to the manifest it runs. With `--fork` it writes to a new one instead:

```sh
aw --fork                 # try things out without touching ./aw.toml
AW_FORK=true aw run work  # the same with the variable
```

The first change the agent makes creates a fork, a named manifest in the aw home that starts as a copy of the one you run, and says so:

```
⑂ forked aw.toml as proj-fork-1; this session's changes go there
↻ manifest reloaded: gh added to tools  hook edit
```

From then on the session runs the fork: later changes go to it, `/manifest undo` undoes them there, and edits to the original file no longer reach the session. The original is never written. aw asks about a change exactly as it does without `--fork`, and a change you decline makes no fork; neither does a session that changes nothing.

When the chat ends, aw prints the fork's name below the session's id. `aw run proj-fork-1` runs it from any directory, `aw run proj-fork-1 --fork` branches from it into `proj-fork-2`, and `aw ls` shows what each fork was made from. See [Forks](03-manifests.md#forks) for what is in one.

`--fork` works on `aw` and `aw run`, also with `-m`, `-p`, piped input and `-s`. `AW_FORK` takes `true` or `1`, and `false` or `0`.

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

Slash commands work in a chat, where you type each line at the terminal. The prompt of a one-shot run (`-p`) and lines piped into aw are never commands: a line such as `/set …` in piped text is sent as a message, so text nobody typed cannot change the session. In a chat, a slash command is never sent to the model. The input hook answers its own and sends the rest to the session's command registry, which routes each to whoever offers it. With the default hooks you have:

| Command | Comes from | Does |
|---|---|---|
| `/help` | the input hook | Lists every command, with its arguments and where it comes from. |
| `/quit` | the input hook | Ends the chat. |
| `/set [<hook>.<key> [<value>]]` | aw | Alone, lists the settings that may change now, their values and where each comes from. With a setting, changes it from the next turn. Without a value, it offers the setting's values. The default driver's settings include `queued` for message timing and `reload` for manifest reload timing. |
| `/queued [<value>]` | driver | Sets when waiting messages enter the conversation, either `between-steps` or `next-turn`. |
| `/reload` | aw | Queues a reload. aw answers `the manifest reloads when the current driver allows, or next turn`. See [Reloading](03-manifests.md#reloading). |
| `/model [<id>]` | the model hook | Changes the model from the next turn. Alone, lists the models the provider offers, the current one marked, to pick with the arrow keys and Enter. |
| `/effort [<level>]` | the model hook | Changes how much the model thinks, from the next turn. |
| `/compact` | `aw-context-compact`, when you add it | Summarises older turns now. |
| `/skills [off [name]]` | `aw-skills`, when you add it | Alone, lists the skills, the active ones marked `●`, and any problems with them. `off` unloads every active skill, `off <name>` one. |
| `/<skill> [request]` | `aw-skills`, when you add it | Loads the skill and sends the request, or `Use the <skill> skill.` without one. See [Skills](03-manifests.md#skills). |
| `/manifest [undo]` | `aw-tools-manifest`, which setup offers to add | Alone, shows the manifest file and the default hooks below it. `undo` restores the file as it was before the last edit the agent made, asking first when that widens; see [Edits from the agent](03-manifests.md#edits-from-the-agent). |
| `/usage`, `/show-usage` | `aw-status-usage`, when you add it | Shows the session's usage; switches the usage on the status line on or off (see [The status line](#the-status-line)). |

A component may give a runtime setting its own command or offer other [commands](05-writing-hooks.md#settings-and-slash-commands). Typing the command of an on-or-off setting alone switches it on, and typing it again switches it off. `/help` lists what your manifest has. A setting change takes effect from the next turn. The driver reads its updated settings when the turn starts. Other hooks start again with their new settings and keep the conversation and what they remember. If a hook cannot start again, it keeps running as it was and you are told why ([AW0227](08-error-reference.md#aw0227)).

```
› /model claude-sonnet-5-5
anthropic.model is now claude-sonnet-5-5, from the next turn
› /set anthropic.effort huge
error[AW0138]: setting `anthropic.effort` cannot be `huge`: it takes one of low, medium, high, xhigh, max
```

Values are typed as they are, never `{ env = "NAME" }`: a setting changed in the chat or by a flag never reads the environment ([AW0139](08-error-reference.md#aw0139)). Changes last for the session and are not written to the manifest. When two hooks offer a command of the same name, type it with the hook's name, such as `/compact:compact` for the `compact` hook's `/compact`.

A line that starts with `/` but names no command is read like this:

| You type | aw |
|---|---|
| `/modle`: no such command, and nothing after it | answers `unknown command /modle; /help lists the commands` |
| `/fix the bug`: no such command, with text after it | sends it to the model as a message |
| `/help me debug this`, `/quit smoking`: `/help` and `/quit` are commands only on their own | sends it as a message |
| `/etc/hosts: what is it?`: not a command's name | sends it as a message |

So a mistyped command with a value, such as `/modle claude-sonnet-5-5`, goes to the model. Tab completes every command in the registry. History keeps the last 1000 messages.

## What you see

```
› what do my notes say?
⠋ thinking 2s
Let me look.
? Allow read_file?
    path = "notes.txt"
  [y] yes  [n] no  [a] always, every read_file call this session yes
✓ read_file path = "notes.txt"  0.1s
The notes say **buy milk**.
```

- A dim spinner shows while the model has not answered yet.
- Answers stream as they arrive, with light Markdown: headings and **bold** emphasised, `code` highlighted, code blocks set off with a dim rule.
- Thinking is hidden and summarised as `thought for 6s`; set `show_thinking = true` in the output hook's config to see it dim.
- After approval, a tool call shows its name and argument summary with a spinner and the time so far while it runs, and the tool's latest output under it (see [Live tool output](#live-tool-output)); a call finishing within 80 ms goes straight to its final line. `✓` marks success; `✗` marks failure, refusal or interruption. A failure can show up to three nonblank detail lines; a refusal shows its reason. A result's status precedes its duration, as the shell's does: `✗ shell cargo test  exit 101 · 4.2s`. Duration excludes approval time. MCP names include the server: `✓ github/search_issues is:open  0.8s`. The call lines wrap above the input row, hide during questions and update independently for concurrent calls.
- Without Unicode, the spinner and marks use ASCII (`|`, `+`, `x`); `NO_COLOR` removes colour while retaining the marks. In one-shot runs or without a terminal, tool activity is plain stderr: `shell cargo test: started`, then `shell cargo test: ok (1.3s)` or `failed (...)` / `interrupted (...)`. A refusal has only a `refused: reason` line.
- An error during a turn, such as the provider rejecting the key, is shown in place and the prompt returns.
- Hooks granted `status` lines keep them under the input while you type and under the spinner, the answer and the input line during a turn, such as usage and cost after each turn. They are not part of the scrollback and go away when the chat ends.

### Live tool output

While a tool call runs, its line counts the time up and the last lines the tool printed show under it, so a long command never looks hung:

```
⠼ shell cargo test  48s · 31/40 tests
  │    Compiling aw-engine v0.1.0
  │ test graph::tools::gates_every_call ... ok
  │ test graph::tools::refuses_unlisted ... ok
  │ warning: unused variable `x`
  │ test graph::bridge::futures_bridge ... ok
› and then commit█
```

- The lines are the tool's latest output, five by default (`live_lines` in the `ui` hook's config, `0` to `20`; see [Settings of aw's components](03-manifests.md#settings-of-aws-components)). Standard output is dim, standard error yellow. A line that rewrites itself with a carriage return, such as a progress bar, is shown as it now reads. Each output line is cut to the terminal's width with `…`, also after you resize it; the call's own line wraps.
- A tool that reports where it is shows that after the time: a few words (`31/40 tests`) and how much is done (`42%`). `aw-tools-shell` reports its command's output, `aw-tools-fetch` the bytes a `download` has written, and `aw-mcp` the progress an MCP server sends.
- **The deadline.** A tool that reports its time limit, as `aw-tools-shell` does from the hook's `call_timeout_ms` ([Limits](04-capabilities-and-limits.md#limits)), shows how long is left during the last fifth of it, in yellow: `⠼ shell cargo test  4m 05s · 55s left`. When the time is up, the command is killed with every program it started and the line ends with how long it had, as `✗ shell cargo test  timed out after 300s · 5m 00s`.
- When the call ends, the live lines go away and the call's one line stays, as above, with the first lines of a failure dim beneath it.
- A call shows only once it is approved. While a question is on screen, the running calls' lines and output are hidden; they come back once you answer.
- With colour off, nothing is coloured; without Unicode, the gutter is `  | ` and the cut mark `~`.
- What you see is never what the model sees: the model gets the tool's result only, exactly as it would without live output.

Live lines are shown only in a chat. `-p`, piped output and `aw -s` show none, and their tool lines on stderr are as before.

**Programs that print in blocks.** A program writing to a pipe rather than a terminal often holds its output back and prints it in blocks of a few kilobytes, or only when it ends; many C programs, Python and `grep` do. aw's shell tool runs commands with pipes, so such a program shows nothing live until it prints a block. Ask it for line-by-line output where it has an option for it, such as `python3 -u`, `grep --line-buffered` or `stdbuf -oL <command>`.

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
- When a gate asks to approve a tool call or aw asks to approve a manifest change, the line and queue are hidden while your keys answer the question. They come back as you left them.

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
source = "aw:driver-default@0.3"
config = { queued = "next-turn" }
```

During a chat, `/set driver.queued next-turn` gives each queued message its own turn, and `/set driver.queued between-steps` lets plain messages enter a running turn. `/set driver.reload next-turn` or `/set driver.reload next-step` changes when the driver allows [manifest reloads](03-manifests.md#reloading). Each setting change applies from the next turn. Other drivers define their own rules for queued messages.

Slash commands always wait for the turn to end, and so does everything you queued after one: a command runs between turns, as if you had typed it at the prompt, so `/model` or `/set` never change anything halfway through a turn. Any queued line that starts with `/` waits, even one that is a message, such as `/etc/hosts: what is it?`. `/quit` sent during a turn ends the chat once the turn ends. **Anything you queued after `/quit` is never sent, and is lost when the chat ends.**

## Your terminal's tab and title

In Windows Terminal, Ghostty, kitty, WezTerm, VS Code, iTerm2 and VTE terminals (GNOME Terminal, Tilix), aw shows what it is doing in the tab or taskbar while you chat: busy while it works, paused while it waits for you to answer, an error when a turn failed, and nothing when it waits for your next message. Where the terminal keeps a stack of titles, the window title reads `aw · working`, `aw · needs you`, `aw · error` or `aw`, and goes back to what it was when aw exits.

Turn it off, on for a terminal aw does not recognise, or change the title in the manifest:

```toml
[aw.terminal]
osc = "off"                       # "auto" (default), "on" or "off"
title = "{manifest} · {state}"    # "" leaves the title alone
```

aw also reports its state with OSC 7501, the [Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status), for terminals, multiplexers and programs that run aw: `working`, `blocked` on a permission or a question, `done` when a turn has finished, `error` when it failed, and `idle` before the first turn or after you stop one with Ctrl-C. It clears the status when it exits, or leaves `error` if it exits with one. This needs no setup and is sent to every terminal; those that do not know it ignore it. Turn it off in the manifest, or for one run with `AW_PROGRAM_STATUS=off`, which goes before the manifest:

```toml
[aw.terminal]
program_status = "off"            # "on" (default) or "off"
```

`osc = "off"` turns this off too, whatever `AW_PROGRAM_STATUS` says.

Nothing is sent with `-p`, `-s`, piped input or output on stderr that is not a terminal. See [Manifests](03-manifests.md#awterminal).

## The status line

`aw-status-usage` keeps one line under the input from the first answer on. It is not one of the default hooks; add it to your manifest (or ask the agent to, with the manifest tools) with one status line:

```toml
[[hook]]
name = "usage"
kind = "output"
source = "aw:status-usage@0.3"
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
source = "aw:status-usage@0.3"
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

The preview shortens long values and nested structures. Press `e` when offered to expand them before choosing. A value that looks like binary data, such as a long run of base64, is shown as its size (`<base64, 3.5 KB>`) in the preview and written out in full when expanded. A shell `command` and a program's `args` are never replaced by a size: what would run is always shown as text. Only arguments supplied in the call appear. Fixed program prefixes from configuration, environment variables and secrets resolved by the host are excluded. Arguments themselves can contain sensitive data.

Answer with one key; `a` also takes Enter.

| Key | Does |
|---|---|
| `y` | Runs this call. |
| `n`, Enter, Esc | Refuses it. The model is told the call was refused and can carry on. |
| `a`, then Enter | Runs it, and every later call of the same tool this session, whatever its arguments: `a` on `shell` allows every later command. Any key other than Enter goes back to the question. The answer covers calls from the same caller only (the agent itself, or the hook the prompt names); a call of the same tool from another hook is asked about again. It also covers the tool only as it was offered when you answered: if its description or input schema changes later, as when an MCP server changes the tool, you are asked again. |

Only `a` needs Enter, because it reaches past the call you are looking at: a key you typed ahead for something else cannot give it.

Keys typed before a question appeared never answer it. While a turn runs, what you type goes into the input row as the next message. Where there is no input row, as while aw starts or in a one-shot `aw run -p` at a terminal, aw discards what was typed each time the agent prints, so only keys pressed with the question on screen count; text typed ahead for your shell during such a run is lost.

To allow tools without asking, give the gate an `allow` list:

```toml
[[hook]]
name = "gate"
replace = true
kind = "gate"
path = "../target/wasm32-wasip3/release/aw_gate_ask.wasm"
config = { allow = ["read_file", "list_dir"] }
```

### Approval modes

`--approval` picks how the default gate decides for one run of `aw` or `aw run`:

| Mode | What the gate does |
|---|---|
| `ask` (default) | Tools in `allow` run; any other call is asked about, as above. |
| `allowlist` | Tools in `allow` run. Any other call is refused without asking, and the model is told `only tools in the gate's allow list run (approval mode allowlist)`. With no `allow` list, no tool runs. |
| `allow-all` | Every call runs without asking. The gate logs one warning, `approvals are off (approval mode allow-all): tool calls run without asking`. |

```sh
aw run -p "fix the failing test" --approval allow-all
aw run -p "summarise notes.txt" --approval allowlist
```

- `allow-all` removes the question, not the sandbox: each tool still reaches only what its manifest entry grants. A granted program, such as the shell, runs outside the sandbox with your rights, so use `allow-all` where that is safe, such as a container. See [Capabilities and limits](04-capabilities-and-limits.md#approvals-and-the-sandbox).
- aw's own questions are not tool approvals. A manifest edit or a reload that widens what the agent can do is still asked about in every mode, and still refused without a chat ([AW0230](08-error-reference.md#aw0230)).
- "Always" answers count only in `ask`. The other modes neither use nor change them, so they still hold when you resume the session in `ask`.
- The mode is fixed for the session: neither `/set` nor another command changes it. Other gates in the stack still decide for themselves.
- To always use a mode, set `mode` in the gate's config; `settings.mode = { flag = false }` takes the flag away. A manifest that replaces or removes the default gate does not have the flag.

## Stopping

Ctrl-C while the agent works stops the turn: what was written so far is kept, tool calls the model had not started are dropped, and the prompt returns. With the default driver, no request to the model starts after it, also when you press it at a question such as `Apply?` between two answers.

Ctrl-C while a tool runs stops that call at once: aw kills the programs it started, and its line ends `✗ interrupted` with the time it ran:

```
✗ shell cargo test  interrupted · 12s
```

With the default driver, the model is told the call was `[interrupted by the user]`, and the other calls of the same answer as `not run: the turn was interrupted`; none of them starts. The model is not asked again: the turn ends there. aw kills the program the tool started together with the programs that one started, such as everything a command run through `sh -c` runs; only a program that moved itself to another process group or session, as a daemon does, is left. A second Ctrl-C within two seconds exits aw with code 130. If you have typed something in the input line, Ctrl-C first clears it, and the turn goes on; press it again on the empty line to stop the turn.

If the model's answer breaks off before the model says it is done, the turn ends with `error: the model's answer ended early`. What was written so far is kept and none of the tool calls in that answer run. The turn counts as failed.

If you close the terminal window, or the connection to it ends, the chat ends as with Ctrl-D: an open question is declined, a turn still running stops without asking the model again, and aw exits with code 0. The conversation so far is saved, so you can carry it on with [`aw --resume last`](07-command-reference.md#aw-run). Messages still queued, and text you had not sent, are lost.

When you stop a turn, or it fails, the messages still queued come back into the prompt, so nothing more is sent behind your back. The prompt holds what you had typed and not sent, then each queued message, oldest first, on a line of its own. Edit it as you like; Enter sends it all as one message. Messages the agent had already taken stay in the conversation and don't come back.

When the chat ends, aw prints the session's id in one dim line, and below it `fork <name>` if [`--fork`](#keeping-the-agents-changes-apart) made one. The session's state and log are under that id in the aw home (see [The aw home](07-command-reference.md#the-aw-home)).

## Resuming a session

```sh
aw --resume last          # the latest session of this manifest, started in this directory
aw --resume 0193f3c2      # a session by its id, or the first 8 or more characters of it
aw ls --sessions          # the sessions that can be resumed, the latest first
```

A resumed session goes on with its whole conversation and everything its hooks stored, under the same id. aw says so before the prompt:

```
resumed session 0193f3c2-6b1e-7c40-9a51-2f0d8c7e4b19, 14 messages
```

- `--resume last` takes the most recently used session of the manifest `aw` would run here (or of the one you name with `-m` or `aw run <name>`) that ran in this directory and has a message. When there is none, aw says so ([AW0409](08-error-reference.md#aw0409)); it never starts a new session instead.
- `--resume <id>` works from any directory. The session brings its own manifest, so leave out `-m`; naming another manifest is an error ([AW0509](08-error-reference.md#aw0509)). The agent then works in the directory you are in now, `{cwd}` in the manifest's grants included, and aw says when that is not where the session last ran.
- Directories given with [`--add-dir`](#working-in-more-directories) are not kept with the session: give them again, or the agent works without them.
- The manifest is read as it is now, and approved as for a new session. If its driver is no longer the one the session last ran with, aw says so and goes on.
- What you answered with "always" is kept with the session, and aw warns you of it, naming the gate that remembers: `this session has saved "always" approvals (gate); a new session starts without them`. The default gate uses those answers in approval mode `ask` only, so they do not apply to a run with `--approval allowlist` or `allow-all`.
- Settings changed with a flag or in the chat are not kept: give the flags again.
- If aw was killed during a turn, the conversation is there up to the last thing it recorded. For each tool call without a result, the model is told `the session ended before this call finished. It may have taken effect. Check before you try it again.` aw neither runs them again nor sends your last message again. A call that was running may have done part of its work, so check before you ask for it again.

One aw at a time runs a session: a second one is refused with [AW0221](08-error-reference.md#aw0221) and changes nothing. `--resume` also works with `-p`, piped input and `-s`. Sessions started by an aw from before `--resume` cannot be resumed.

## One prompt

```sh
aw run -p "summarise notes.txt"
echo "summarise notes.txt" | aw run
```

`-p`, or piped stdin, runs one prompt to completion and exits. Only the final answer goes to stdout, as plain text, so it can be piped on; tool lines go to stderr. A failed turn ends the run with exit code 1. So does an answer the model cuts short: the error says `the model's answer ended early`, and nothing is written to stdout when it is piped. Nobody is there to approve tool calls, so a call the gate would ask about fails with [AW0501](08-error-reference.md#aw0501); allow the tools the run needs in the gate's config, or choose another [approval mode](#approval-modes): `--approval allowlist` refuses such a call and lets the model go on, `--approval allow-all` runs it.

`--append-system "…"` adds text after the system prompt for one run, in a chat too, without editing the manifest:

```sh
aw run -p "summarise notes.txt" --append-system "Answer in French."
```

It comes after the default context hook's own prompt; a context hook you add, such as `aw-skills`, puts its text after that. Text that starts with `-` needs `=`: `--append-system="- be brief"`. The operating system limits how long one argument may be (128 KiB on Linux).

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
source = "aw:openresponses@0.3"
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
- `response.incomplete`, `incomplete_details.reason` `max_output_tokens` (the model hit its limit) or `interrupted` (Ctrl-C or SIGTERM, or the model's answer broke off before the model said it was done);
- `response.failed`, with `error.code` the kind of failure: `unavailable` (rate limited, overloaded or unreachable), `server_error`, `invalid_input`, `denied`, `unsupported` or `hook_failed`. aw's own `AW` code and fix are in the stderr log.

The model's text is a `message` item (`response.output_item.added`, `response.content_part.added`, `response.output_text.delta`, … `response.output_item.done`), its reasoning a `reasoning` item with `response.reasoning.delta` events. `usage` adds up every model call of the turn: `input_tokens` includes cached tokens, also given as `input_tokens_details.cached_tokens`, and `output_tokens_details.reasoning_tokens` counts reasoning. `model` is the model that served the turn. `sequence_number` counts every event of the session.

#### aw's extensions

aw's tools run inside aw, so they are not `function_call` items, which the client would run. They are items of aw's own types, in `output` like any other:

| Item | Fields |
|---|---|
| `aw:tool_call` | `id`, `status`, `call_id`, `name`, `arguments` (JSON text) |
| `aw:tool_result` | `id`, `status` (`completed`, or `refused` when a gate or the model's tool list refused the call), `call_id`, `output`, `is_error`, `duration_ms` |

An `aw:tool_call` item is added, `"status": "in_progress"`, when the call starts, and stays open while it runs. It is done (`response.output_item.done`) when the call ends, just before its `aw:tool_result` item: `completed` when it finished or was refused, `incomplete` when the user interrupted it, which also ends the response as `incomplete` with the reason `interrupted`. A call refused before it started, such as one for a tool the model was not offered, still gets its `aw:tool_call` item, done at once as `completed`, just before its result. While the call runs, two events of aw's own carry what it reports:

| Event | Fields |
|---|---|
| `aw:tool_call.output.delta` | `item_id`, `output_index`, `call_id`, `stream` (`stdout` or `stderr`), `delta`: output as the tool printed it, carriage returns included |
| `aw:tool_call.progress` | `item_id`, `call_id`, `status` (a few words, such as `12/40 tests`), `done` (the fraction done, 0 to 1), `deadline_ms` (milliseconds left before the call is killed, as last reported); each field is the latest value, `null` while there is none. Sent when one of them changes. |

```jsonl
{"type":"response.output_item.added","sequence_number":2,"output_index":0,"item":{"type":"aw:tool_call","id":"aw_tc_n_2","status":"in_progress","call_id":"c1","name":"list","arguments":"{}"}}
{"type":"aw:tool_call.output.delta","sequence_number":3,"item_id":"aw_tc_n_2","output_index":0,"call_id":"c1","stream":"stdout","delta":"5%\r10%"}
{"type":"aw:tool_call.progress","sequence_number":4,"item_id":"aw_tc_n_2","call_id":"c1","status":"reading","done":0.25,"deadline_ms":750}
{"type":"response.output_item.done","sequence_number":5,"output_index":0,"item":{"type":"aw:tool_call","id":"aw_tc_n_2","status":"completed","call_id":"c1","name":"list","arguments":"{}"}}
{"type":"response.output_item.added","sequence_number":6,"output_index":1,"item":{"type":"aw:tool_result","id":"aw_tr_n_3","status":"completed","call_id":"c1","output":"a\nb","is_error":false,"duration_ms":7}}
```

The output and progress are for showing only: the response's `output` holds the call and result items, and the model sees only the result.

A question from a gate or another hook is an `aw:approval_request` event: `id`, `response_id`, `text`, `choices` (`key` and `label`), `default` and `source`. For a tool approval it also carries `tool_call` with `id`, `name` and the full `arguments` (a JSON object, or the original string if it is not an object). Clients rendering these unescaped arguments must escape them for their display. `approvals` in the hook's config says who answers:

- `"deny"` (default): aw answers with the choice that declines (keyed `n`, `no` or `deny`, or labelled no or deny) and adds `"auto_denied": true` and the `choice` to the event. A question with no such choice fails the call that asked it.
- `"client"`: the client answers with `{"type": "aw:approval_response", "id": "appr_1", "choice": "y"}`. Lines that come before the answer wait and run after it. Changing `approvals` widens the agent, since it hands the client the approval of tool calls.

| `config` | Default |
|---|---|
| `approvals`: who answers questions, `"deny"` or `"client"` | `"deny"` |

#### Session ids

Response ids are `resp_<session>_<n>`, item ids `msg_…`, `rs_…`, `aw_tc_…` and `aw_tr_…`, and approval ids `appr_<n>`. The hook keeps its id counter and the last response id in its state for the session.

[← Concepts](01-concepts.md) · [Back to contents](contents.md) · [Next: Manifests →](03-manifests.md)
