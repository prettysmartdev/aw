# CLI UX

Binary: `aw`
Home: `~/.aw`, or the XDG base directories (see Files and locations)

aw should feel calm, fast and obvious. It says little when things work, shows progress when something takes time, and when something fails it says what happened, where, and exactly what to do next. This document is the standard for every message, prompt and screen. Commands and flags themselves are defined once in `CommandCatalogue` and rendered into `docs/` from it.

## Principles

- **Quiet success.** Nothing is printed for work that was not needed (cached components, unchanged locks). A command that did real work ends with one short summary line.
- **Progress for anything over ~200 ms.** A spinner for indeterminate work, a progress bar for known sizes. Never a frozen terminal.
- **Every error is actionable.** It names the problem, points at the cause, and gives the fix as something the user can run or paste.
- **One way to do things.** Bare `aw` starts a chat. Every other command is `aw <verb>`.
- **Scriptable by default.** When stdout is not a terminal, output is plain, stable and free of decoration. Commands that report data take `--json`.

## Streams, terminals and colour

- Results go to stdout; progress, prompts, warnings and errors go to stderr. In stdio mode stdout carries only protocol lines (see [Stdio mode](#stdio-mode)).
- Decoration (colour, spinners, bars, cursor movement) appears only when the stream it is written to is a terminal.
- Colour follows `--color auto|always|never`, then `NO_COLOR` (disables), then `CLICOLOR_FORCE` (enables), then terminal detection.
- Palette, used sparingly and never as the only signal:

| Use | Style |
|---|---|
| Errors, denials | red, prefixed `error:` |
| Warnings | yellow, prefixed `warning:` |
| Success marks | green `✓` |
| Names (hooks, components, commands, settings) | cyan |
| Secondary detail (durations, digests, sizes, hints) | dim |
| User prompt marker | bold `›` |

- Symbols degrade to ASCII (`*`, `+`, `x`, `>`) when the terminal does not support Unicode.
- Text wraps to the terminal width; nothing relies on a minimum width.

## First run

Bare `aw` with no manifest anywhere (see manifest selection below) starts setup inline, then goes straight into chat:

```
$ aw
Welcome to aw. Let's set up your first agent.

? Model provider  › Anthropic   (ANTHROPIC_API_KEY found)
                    OpenAI
                    Ollama      (local, at localhost:11434)
✓ Anthropic  12 models listed
? Model           › claude-fable-5-2 (recommended)
                    …
? Let the agent read and edit files in the current directory, and in any you name with --add-dir? › Yes
? Let the agent add hooks and change its own setup? › No

✓ Saved ~/.aw/manifests/default.toml
✓ Ready  7 fetched, 7 compiled  3.8s

› add a model and usage status line  ⇥ tab
```

- At most four questions, each with a sensible preselected default. An OpenRouter preset of `aw-model-openai` is planned (#13); until it lands OpenRouter is not offered. The providers are the setup presets of the default model components (or of the component given with `aw init --model <source>`), read from their metadata: the host keeps no list of providers. Presets whose API key variable is set come first, marked; then hosted ones whose key is missing; then local servers, marked with the address they would use, which aw does not probe. A question with only one possible answer is not asked.
- Once a provider is picked, its model hook lists the models its backend offers (`model.models()`), sandboxed with only the preset's grants, while a status line shows `listing`. The preset's recommended model comes first, then the listed ones, at most 20. Listing is skipped when the key is missing; when it fails or the hook cannot list, a warning says why and setup offers the models the preset suggests.
- If the chosen provider's key is missing, setup saves the manifest, says which variable to set and how, and exits with code 2 instead of asking for the secret.
- A variable that moves a provider's endpoint, such as `OLLAMA_HOST`, `ANTHROPIC_BASE_URL` or `OPENAI_BASE_URL`, is followed, and the hook is granted the moved host; an address aw cannot read is AW0130.
- The result is a normal named manifest in the aw home; `aw init` runs the same flow on demand, and `aw init --global <name>` creates further named manifests. `aw add <model component>` asks the same provider and model questions for the component it adds, and offers the preset's grants for consent.
- Without a terminal, first run does not prompt: it fails with exit code 2 and tells the user to run `aw init`.
- `aw init` without a terminal takes the first provider and its recommended model, and grants no file access (neither `{cwd}` nor `{add-dir}`) and leaves out the manifest tools: nobody answered the questions, so the default of deny applies.
- A yes to the question about files grants the file tools `{cwd}` and `{add-dir}`, both `rw`; a no leaves the file tools out. A question too long for the terminal has its answers on the lines below it.
- A yes to it also adds `aw-context-system` as the hook `project`, reading `AGENTS.md` in `{cwd}` with a read-only grant of that directory and `required = false`, so the agent follows a project's instructions from the first message. It is no question of its own, and a no, or no terminal, leaves it out. Without an `AGENTS.md` nothing is printed; one that cannot be used is one warning and the chat goes on. Only `{cwd}/AGENTS.md` is read, never one in a parent directory, and manifests that exist are not changed.
- `--add-dir` given to the first run is checked before the questions and holds for the agent they set up.
- The last question adds `aw-tools-manifest` with `permissions = { manifest = true }`, written into the new manifest as its own entry (never a default hook), so the agent can add hooks and change its setup when asked; every widening change it makes is still approved at the terminal (`security.md` rule 23).
- The first line read after the very first run's setup shows the suggestion `add a model and usage status line` (see Input below): a first message that asks the agent, through the manifest tools, to add `aw-status-usage`. It is shown once, in that session only; `aw init` and later runs never show it.

## Fetching and preparing components

- Cached components produce no output.
- Otherwise one live block on stderr: a row per component being fetched, with a bar, size and rate, then a spinner per component being compiled, collapsing to one summary line when done:

```
  aw:model-anthropic@0.2  ━━━━━━━━━━━━━━━━━━──  2.1/2.4 MB  6.3 MB/s
  aw:tools-fs@0.2         compiling ⠼
✓ Ready  3 fetched, 2 compiled  2.4s
```

- Without a terminal: one line when each component starts and finishes, no bars.
- Interrupted downloads resume; retries are shown as a dim `retrying (2/3)` on the row, not as errors.
- A row is named by the source as written (`aw:tools-fs@0.2`), or by the hook for a local file.
- A registry that cannot be reached, refuses access or sends bytes that do not match their digest ends the command with an error naming the registry, the source and the hook, and a fix: check the network, set `AW_REGISTRY_AUTH=<registry>=<token>` for a private component, or `aw update` when a pinned component is gone.
- `aw check`, `aw update` and `aw trust` start no hook, so they work when a variable a hook's config reads is not set. Every other check of the reference still applies (AW0149, AW0150, AW0151). `aw`, `aw run`, `aw test`, a reload and a manifest edit need the variable (AW0114).
- `aw check` warns once for each hook and unset variable, also for a manifest that is not approved, and exits 0 when nothing else is wrong:
  ```
  warning: hook `anthropic` reads ANTHROPIC_API_KEY, which is not set; `aw run` needs it
  ```
  `aw check --json` prints no such warning and lists every reference instead, as `"unset": [{"hook", "var", "path"}]`, empty when there is none. `aw update` and `aw trust` say nothing about them; the question `aw trust` asks shows every variable the manifest reads, set or not.
- `aw check` warns once for each hook and stack when the hook's component asks to stand first in the stack (`outermost` in its metadata, `aspec/architecture/wit.md`) and other hooks of the same stack stand above it. The warning names them, from the top, and says what to do; it also goes to stderr with `--json`, and the command still exits 0:
  ```
  warning: hook `journal` asks to stand first in the `model` stack, but `retry` stands above it, so it does not see the calls `retry` makes or answers itself; move its `[[hook]]` entry above `retry`
  ```
  A named stack is written `model/cheap`. Moving an entry does not move a default hook, a plugin's hook or one with `replace = true`, which keep the place of a layer below the manifest's entries; for these the fix is ``name it in `[aw] remove` and add its component as a new `[[hook]]` entry above `retry` ``. Of two hooks of one stack that both ask, the lower one gets the warning. A manifest that is not approved gets none, since its components are not loaded.
- `aw inspect` shows the kinds a component asks to stand first in as a line `outermost  model, tools`, left out when there are none; `--json` gives them as the list `outermost`.
- A JSON report gives programs fields, never text to parse: a path is absolute, a digest whole, a permission an object `{"kind", …}` with the same shape in `aw check` and `aw inspect`, a value aw does not know `null`. The fields of both that hold display text (`docs/07-command-reference.md` lists them, each with the field that replaces it) stay as they are until a later release removes them.
- `aw inspect` runs a tools component without config or grants to list its tools. When that fails it warns with the cause, shows the rest and exits 0; `--json` gives `"tools": null` then, and `[]` for a component that offers none:
  ```
  warning: could not list aw_x.wasm's tools: hook `hook` needs config `servers`
  ```

## Errors

Every error has the same shape:

```
error[AW0213]: hook `anthropic` was denied network access to api.anthropic.com:443
  --> ~/.aw/manifests/default.toml:14:1
   |
14 | [[hook]]
15 | name = "anthropic"
   |
help: grant it in the hook's permissions:
      permissions = { http = ["api.anthropic.com:443"] }
```

- `error[CODE]:` then one sentence in plain language, naming the hook, component, file or setting involved.
- A source pointer whenever a manifest, lock or plugin file is involved.
- `help:` with the fix: a command to run, a line to paste, or a value to set. If there are several fixes, the most likely one comes first.
- Codes are stable and documented in `docs/08-error-reference.md`. `aw explain <code>` prints the longer explanation.
- No stack traces, Rust type names or raw Wasmtime messages. With `-v`, the underlying cause chain is printed dim beneath the error.
- Errors from components inside a chat are shown inline (see below) and do not end the session.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Runtime failure (a component trapped, a fetch failed, a provider error ended a one-shot run) |
| 2 | Invalid usage or configuration (bad flag, invalid manifest, missing secret, input needed but no terminal) |
| 3 | Integrity failure (digest mismatch, unsupported or invalid component) |
| 4 | Not found (manifest, component, plugin, file) |
| 130 | Interrupted by the user |

Every `AwError` variant maps to exactly one class through an exhaustive match.

## Chat

The chat is a clean, line-oriented terminal conversation, not a full-screen TUI. It scrolls naturally, survives copy and paste, and works in any terminal and over SSH. The input and output hooks (`aw-input-stdin`, `aw-output-cli`) implement it on top of `aw:host/terminal`.

### Input
- Prompt marker `› ` in bold. Line editing, history (persisted per manifest in the aw home), and bracketed paste come from the host line editor.
- Enter sends. Alt-Enter or Ctrl-J inserts a newline; pasted multi-line text stays one message.
- A suggested next message shows in the empty input line as a dim placeholder followed by a dim `⇥ tab` (`tab` without Unicode). Tab puts it into the line, Enter then sends it; typing anything else replaces it, and it never sends itself. Layer 2 decides what is suggested and when, the host's first-run onboarding or a hook granted `suggest = true` (`aw:host/terminal.suggest`); the frontend only draws it and binds Tab. It applies to the next line read only, and never to a one-shot run.
- Tab completes slash commands and file paths; completing a command's arguments is planned (no issue yet). The slash commands are the session's registry (`aw:host/commands`): the main input hook's own, the built-in `/set`, each setting's command and each hook's commands, never a list in the host's frontend.
- The line editor returns each line as typed, and the input hook dispatches slash commands, in a chat only: the prompt of a one-shot run and piped input are text nobody typed at the prompt, so there every line is a message, also one that starts with `/`. `aw-input-stdin` handles `/help`, which lists every slash command with its arguments, a one-line summary and where it comes from, and `/quit`; it sends any other `/word` line to the registry. A command's text is shown as it returns; a command that submits a message starts a turn with it; a command that asks a question shows the picker, then runs with the answer. A line that names no command is read by the slash rule below.
- **Slash rule.** People start messages with `/` too, so `aw-input-stdin` takes only a lone unknown `/word` for a mistyped command:

  | Line | Result |
  |---|---|
  | `/modle` (unknown, nothing after it) | `unknown command /modle; /help lists the commands` |
  | `/fix the bug` (unknown, with text after it) | sent to the model as a message |
  | `/review this PR` (a command that exists) | runs the command |
  | `/help me debug this` | sent as a message: `/help` and `/quit` are commands only on their own |
  | `/etc/hosts: what is it?` | sent as a message |

  The rule is for lines the user sent; the answer to a command's question is never sent as a message. During a turn any queued line that starts with `/` still waits for the turn boundary, where the rule decides what it is.
- `aw --message TEXT` (also on `aw run`) starts the chat with a message and leaves it open. The message is a line already sent when the input hook first reads: it is printed as a normal user line (`› fix the failing test`), its turn starts at once, and it is read as if typed, so a slash command runs and the slash rule applies. aw's own questions (trust, first-run setup) come first and never take it, nor does a question a hook asks. It is delivered once and never stored: if aw stops before it is read, it is lost. No suggestion shows with it, the first run's included. Ctrl-C before it is read puts it into the prompt to edit. Control characters in it are not drawn.
- `--message` conflicts with `-p` and `-s`, and text of only white space is `the message given with --message is empty` (AW0500). Without a terminal on stdin there is no chat to start, so it is refused before anything runs: `--message starts a chat, which needs a terminal to type in` (AW0500), with `aw -p <TEXT>` as the fix.
- A refused command (a value of the wrong type, a reference, an unknown setting, a failing hook command) is shown as an error, with its code and fix, and the chat goes on. A setting changed with `/set <hook>.<key> <value>` or its command (`/model claude-sonnet-5-5`) answers `llm.model is now claude-sonnet-5-5, from the next turn`; `/set` alone lists the settings that may change, their values and where each comes from. A setting command without a value toggles a `bool` setting (it answers `<hook>.<key> is now true, from the next turn`, then `false` the next time); for any other type, such as `/model`, it opens a picker of its values with the current one marked and chosen by Enter; `/model` lists the models the hook's backend offers, else its preset's suggestions.
- Pickers read single keys: characters, Enter, Escape, Tab, the arrows, and named keys such as `page-up` or `f1`. A question whose answers have one-character keys takes the key; a longer list is one line, `? The model to use.  ‹ Claude Opus 5.5 (current) ›  2/4  ↑↓ enter`, the setting's doc as the question, that the arrows and Tab move through, Enter picks and Escape cancels.

### Reloads
- aw watches the manifest it runs and its lock. A change, `/reload` or `SIGHUP` queues a reload. A batch that only changes model, context, tools or gate hooks can apply between tool steps when the driver calls `aw:host/turn.step`. Other reloads wait for the turn boundary, or require a restart. `/reload` answers `the manifest reloads when the current driver allows, or next turn`.
- A reload that narrows or keeps what the agent can do applies with one line: `↻ manifest reloaded: retry added to model` (`~` without Unicode), followed, dim, by what started it: `changed on disk`, `/reload`, `SIGHUP` or `hook edit`. A reload that finds nothing to change says so the same way, `↻ manifest reloaded: no changes  changed on disk`, so no reload is ever silent.
- When a reload applies between steps, its usual line appears between the tool output and the next completion, for example `↻ manifest reloaded: gh added to tools  hook edit`. If the batch must wait for the turn boundary, aw shows a dim line once per queued change, for example `manifest change waits for the end of the turn: ui changed (output)`. At the turn boundary it shows the usual reload line if the change applies. A driver that never calls `step` processes queued reloads at the turn boundary and skips the deferral line.
- A reload that widens what the agent can do asks first, drawn by aw itself:
  ```
  ? The manifest changed. These changes widen what the agent can do:
    ▲ fs: http evil.example:443 (new)
      anthropic: config model changed

  --- aw.toml
  +++ aw.toml
  @@ -28,1 +28,1 @@
  -permissions = { fs = [...] }
  +permissions = { fs = [...], http = ["evil.example:443"] }

  ? Apply?  [y/N]
  ```
  Widening lines are marked, removals red, additions green. `y` then Enter applies, so one key typed for the chat cannot approve (`security.md` rule 23). `y` or `Y` shows that it was taken and what to press next, on the question's line:
  ```
  ? Apply?  [y/N]  yes: press Enter to apply, any other key to go back
  ```
  Enter then applies the change, a second `y` does nothing, and any other key clears the line and returns to `? Apply?  [y/N]`, where nothing has been answered yet. At the question itself any other key, Enter alone included, declines with `manifest reload declined; the agent runs as before`. The file stays as edited. A reload, a hook's manifest edit and `/manifest undo` ask this way; the trust question (Files and locations) reads a whole line instead. At a step boundary the question opens between completions and the chat input keeps its queued lines while the question is open. Ctrl-C declines the reload and interrupts the turn, at the question and at the confirmation; the default driver then sends no other model request in that turn, nor prepares one.
- Without a chat (`-p`, piped input) a widening reload is refused with AW0230; a manifest that cannot be read, resolved, fetched or started, or a change the session cannot take (the driver, `[aw.paths]`, `[aw.log]`), is AW0231. Both keep the agent as it was. A plugin that changed since it was pinned is AW0231 too, reported before any question. A plugin's hook that is not started for that reason while the session runs has the same code, cause and fix: ``error[AW0231]: hook `devtools:mcp` was not started: plugin `devtools` changed since it was pinned in the lock file``. A manifest that cannot be watched is the warning AW0232.
- A hook granted `manifest = true` (such as `aw-tools-manifest`) changes the manifest through aw. After writing the file, aw reloads it at the next boundary that may take the batch and shows the usual line. `aw-tools-manifest` reports the timing from `summary.applies`. It says `It takes effect when the current driver allows, or next turn.` for `next-step`, `It takes effect at the next turn.` for `next-turn` and `aw must restart to load it.` for `restart`. When the edit widens what the agent can do, the same prompt opens with ``? Hook `manifest` asks to change the manifest. These changes widen what the agent can do:`` and declining answers `manifest edit declined; nothing changed`; the file is written only after `y`, and the reload that follows does not ask again. Without a chat the edit is refused with AW0230 and the file is not touched. An edit of the hook's own entry or of an entry holding `manifest` (AW0234), over a file changed on disk (AW0235), naming a hook the file lacks (AW0142), or giving a hook config its component does not read (AW0146) is shown as an error and nothing changes; the hook is told the error and its fix, so the model can fix it. `/manifest` shows the file and the default hooks below it; `/manifest undo` restores the file as it was before the last edit a hook made, asking first when that widens (`? Undoing the last manifest edit widens what the agent can do:`), and answers `undid the last manifest edit (narrowing change)` with the diff, or AW0236 when there is nothing to undo.
- `--fork`, on `aw` and `aw run`, or `AW_FORK` (`true` or `1`, `false` or `0`; anything else is a usage error that names it), keeps the edits hooks make apart: the first one applied makes a named manifest, `<name>-fork-<n>`, and it and the later ones of the session are written there. It goes with `-m`, a name, `-p`, piped input, `-s` and `--resume`. Questions are the same as without it. When the fork is made, after the answer if there was a question, one dim line says so before the reload line (`Y` for `⑂` without Unicode):
  ```
  ⑂ forked aw.toml as proj-fork-1; this session's changes go there
  ↻ manifest reloaded: gh added to tools  hook edit
  ```
  Before that edit `/manifest undo` answers AW0236: the history of the file belongs to the file. A run that changes nothing makes no fork and says nothing.

### Status lines
- Hooks granted `status = N` keep up to N lines each on screen, for example usage, cost and context fill updated after each turn. Each hook has its own slot; slots are drawn in manifest order.
- `aw-status-usage`, a published component the user adds (it is not a default; granted `status = 1`), keeps one line, drawn after the first completion and updated after each completion and at the end of each turn:
  ```
  anthropic · claude-fable-5-2
  anthropic · claude-fable-5-2 · 41.2k in / 5.2k out · cache 2.9k · $0.06 · ctx 18%
  ```
  The provider and model of the latest completion (muted, then accent and bold) always show. The usage after them is off by default, for a cleaner line: config `show_usage = true` turns it on, and `/show-usage` switches it for the session from the next turn. The usage is the session's input and output tokens and tokens read from the cache (`k` and `M` suffixes), its cost and the last request's context fill (muted, yellow from 80%, red from 95%). The cost is the provider's when every completion reported one, else an estimate from the model's prices marked `~$0.06`, else left out; `ctx` is left out when the context window is unknown. Its config can print a dim `turn:` line after each turn and the totals per model when the session ends. `/usage` answers with the totals per model and the context fill (`context: 32.7k of 200k tokens (16%)`), whether the line shows usage or not, and `/set usage.fields [...]` picks and orders the usage fields (`tokens`, `cache`, `cost`, `context`) from the next turn.
- While the user types, the lines sit under the input line; during a turn, under the spinner, the streamed text and the turn's input row. They are not part of the scrollback: they are erased before anything is written and drawn again after it.
- Lines are styled spans: `accent` cyan, `success` green, `warning` yellow, `error` red, `muted` dim, and bold. Control characters are removed and each line is cut to the terminal width with `…` (`~` without Unicode). Redraws are coalesced to at most one every 50 ms.
- Without a terminal, nothing is drawn, and the lines are cleared when the session ends.

### Terminal state
- In a chat, aw tells the terminal what the session is doing, so a tab, taskbar or window title shows it without looking:

  | State | When | OSC 9;4 progress | Title (OSC 2) | OSC 7501 program status |
  |---|---|---|---|---|
  | working | from the driver's `turn-start` until its `turn-end` or `error` | `ESC]9;4;3;0 ST` (busy) | `aw · working` | `ESC]7501;app=aw:state=working ST` |
  | waiting | a hook reads a key through `aw:host/terminal` (a gate approval, a question, a picker), or aw asks to approve a reload or a manifest edit | `9;4;4;0` (paused) | `aw · needs you` | `state=blocked:kind=permission` while a gate's `prompt.ask` is answered, else `state=blocked:kind=question` |
  | idle | the input hook waits for the next line, with nothing queued, and no turn has run yet or Ctrl-C stopped the last one | `9;4;0;0` (clear) | `aw` | `state=idle` |
  | finished | the turn ended with nothing queued; holds until the next turn starts, so a slash command between turns leaves it. A turn that starts straight from a queued line stays working | `9;4;0;0`, as idle | `aw`, as idle | `state=done` |
  | error | the turn failed (the driver's `error`, the completion's own error, or an answer the model cut short); holds until the next turn starts | `9;4;2;0` | `aw · error` | `state=error` |
  | done | every way out: exit, an error, Ctrl-C twice, a panic | `9;4;0;0` | restored | `ESC]7501;state=clear ST`; `state=error` after an error or a panic |

- The program status is the [Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status) (OSC 7501). A report is always the root record (no `id`) of fixed words: it never carries `title`, `msg` or `progress`, so no text from a hook, a model or a manifest can reach it. It is sent only when it differs from the last one. A question that interrupts a state goes back to it. The last report comes once, and only if one was sent before: a run that fails before the chat starts sends none.
- Sequences end with `ST` (`ESC \`). The title aw replaces is saved with `CSI 22;0t` before its first title and restored with `CSI 23;0t` when it is done; titles are written only to terminals known to keep that stack, elsewhere aw sends progress alone. Desktop notifications are not sent.
- `[aw.terminal]` sets it: `osc = "auto"` (default), `"on"` or `"off"`, and `title`, a template using `{state}` (`working`, `needs you`, `error`, nothing when idle; a separator next to an empty `{state}` goes with it) and `{manifest}` (the manifest's name); `title = ""` leaves the title alone. `program_status` is `"on"` (default) or `"off"`. An unknown mode, status or placeholder is AW0145. The title is stripped of control characters and cut to 80 characters. Changing the table is a neutral reload that applies at the turn boundary. The next terminal state uses the new settings.
- `auto` writes only when the run is a chat (no `-p` or `-s`, stdin a terminal), stderr is a terminal, `TERM` is not `dumb`, and the environment names a terminal aw knows: `WT_SESSION` (Windows Terminal); `TERM` `xterm-kitty` or `xterm-ghostty`, or `KITTY_WINDOW_ID`; `TERM_PROGRAM` `ghostty` or `WezTerm`; `TERM_PROGRAM=vscode` (progress only); `TERM_PROGRAM=iTerm.app` (title, and progress when `TERM_FEATURES` has `P`); `VTE_VERSION` 5000 or later. `on` skips the terminal check and sends progress alone to a terminal aw does not know; `off` never writes. `NO_COLOR` does not turn it off. aw sends no query to the terminal.
- OSC 7501 is sent under the same conditions (a chat, stderr a terminal, `TERM` not `dumb`) but to every terminal, as one that does not know it must ignore it: with `auto`, a terminal aw does not know gets it and nothing else. Three switches turn it off, in this order: `osc = "off"` silences everything, whatever else is set; else `AW_PROGRAM_STATUS` decides when it is set (`on` or `1`, `off` or `0`; anything else stops `aw` and `aw run` with AW0156, exit 2, before anything runs); else `program_status` does.
- Components cannot write these sequences: the sanitizer still removes them. The state comes from what the host observes: the driver's calls to the output stack, key reads and which hook asks.

### Output
- While waiting for the first token: a dim spinner with elapsed time, `⠼ thinking 3s`. It disappears when text arrives.
- Assistant text streams as it arrives, wrapped to the terminal. Light, streaming-safe Markdown: headings and **bold** emphasised, inline code highlighted, fenced code blocks set off with a dim rule and language label. No full-screen redraws.
- Thinking text is hidden by default and summarised as `thought for 6s`; the `ui` hook's `show_thinking` config shows it dim.
- After gates allow a driver call, its name and argument summary appear with a live spinner; calls finishing within 80 ms go straight to their final line. Duration runs from after approval to the tool's return, excluding the wait for approval:
  ```
  ⠼ shell cargo test  3s
  ✓ read_file path = "src/main.rs"  0.1s
  ✓ manifest_add_hook name = "retry"  neutral · 0.1s
  ✗ shell cargo test  exit 101 · 4.2s
  ✗ shell sleep 60  interrupted · 2.1s
  ```
  Up to three nonblank lines of a failing result are shown dim beneath it; successful results stay collapsed. Live lines wrap above the input row, hide during questions and update independently for concurrent calls. ASCII terminals use an ASCII spinner, `+` and `x`; `NO_COLOR` removes colour without removing marks.
  A call the gates or the host refused shows as refused, with the reason. A refused call made by a hook other than the driver (`security.md` rule 9) is shown the same way, its reason naming the hook (``hook `ctx` may not call tools``), and is logged at warn.
  A result's status, when the tool gives one, sits before the duration: a manifest edit shows its class (`narrowing`, `neutral`, `widening`) or why it changed nothing (`denied`, `conflict`, `needs approval`, `declined`). In one-shot or non-terminal output, stderr instead gets plain `name arguments: started` and `name arguments: ok (1.3s)`, `failed (status, duration)` or `interrupted (duration)` lines; an unstarted refusal gets only `name arguments: refused: reason`.
- While a call runs, in a chat whose stderr is a terminal, its line shows the elapsed time and what the tool reports (a status and the percentage done), and the tool's latest output shows under it as live lines (`aw:host/terminal.set-live`), five by default (the `ui` hook's `live_lines`, 0 to 20):
  ```
  ⠼ shell cargo test  48s · 31/40 tests
    │    Compiling aw-engine v0.1.0
    │ test graph::tools::gates_every_call ... ok
    │ test graph::tools::refuses_unlisted ... ok
    │ warning: unused variable `x`
    │ test graph::bridge::futures_bridge ... ok
  › and then commit█
  ```
  Time reads `48s`, then `4m 05s`. When the tool reported its deadline (`aw-tools-shell` does, from `call_timeout_ms` through `child.time-limit`), the last 20% of it adds the time left and turns the time warning-coloured: `⠼ shell cargo test  4m 05s · 55s left`. Live lines sit directly under the cursor's line, above the queued lines, the turn's input row and the status lines, and are redrawn with them. stdout lines are dim and stderr lines warning-coloured; a carriage return rewrites the line it ends, as a progress bar does. Each output line is cut to the terminal's width with `…`, also after a resize; the call's own line wraps. With colour off nothing is coloured; without Unicode the gutter is `  | ` and the cut mark `~`. A question about the call hides its live lines until it is answered. When the call ends, the live lines vanish and only the line with its result stays, as above, with the first lines of a failure dim beneath it. A call that times out ends `✗ shell sleep 600  timed out after 300s · 5m 00s`. `-p`, piped output and `-s` show no live lines and no ticking line; plain-mode tool lines on stderr are unchanged.
- Progress is never part of the conversation: the model sees a tool's result exactly as it would without live output.
- Errors inside the session (provider error, component trap, timeout) are shown inline in the standard error shape, and the prompt returns.

#### Typing during a turn
- In a chat whose stdin and stderr are terminals, the input line stays open while a turn runs: a row with the prompt marker under the streamed text and tool lines and above the status lines, redrawn with them, so output never lands inside it. The row draws its own cursor (reverse video) and the terminal's cursor is hidden until the row goes. `-p`, piped stdin and `-s` have no row.
  ```
  ⠼ shell cargo test  3s
  queued · run the tests again
  queued · /quit  end the chat
  › and then commit█
  anthropic · claude-fable-5-2
  ```
- The row edits one message: characters, Backspace, Delete, Left and Right, Home or Ctrl-A and End or Ctrl-E on the cursor's line, Ctrl-U to delete to the start of the line, Alt-Enter or Ctrl-J for a new line (each line of the message gets a row, indented under the first), and bracketed paste, which goes in as typed. A line wider than the terminal scrolls to keep the cursor in view. There is no history, completion or suggestion in the row; Up, Down, Tab, Escape and Ctrl-D do nothing.
- Enter sends the message: it is **queued**, and the row clears. A message of only white space is dropped. Each queued message shows dim above the row as `queued · <message>` (`queued - ` without Unicode), oldest first, a new line in it shown as ` ↵ ` (` / `), control characters removed, cut to the width with `…`. A queued slash command shows the summary its command has in the session's command list after it, dim (`queued · /quit  end the chat`); a command the list does not know shows none. The frontend only looks the summary up; it never writes command text of its own.
- The queue is append-only: no key edits, recalls or drops a queued message. Ctrl-C is the way to take them back (see Interrupts and exit).
- The driver decides if and when queued messages enter the conversation. When one is taken, mid-turn through `input.take-waiting` or at the boundary as the next turn, it leaves the queued lines and is printed into the transcript as a normal user line (`› run the tests again`) at that point. Slash commands are never taken mid-turn: a queued slash command, and everything queued after it, wait for the boundary, where the input hook dispatches it as if typed at the prompt. A queued `/quit` therefore ends the chat after the current turn, and what was queued after it is never read. The default driver takes plain messages between tool steps (`queued = "between-steps"`), or leaves each for a turn of its own (`queued = "next-turn"`).
- When a turn ends with messages still queued, the next turn starts from the first of them without showing the prompt; the turn input opens again with the text typed and not sent. When nothing is queued, the prompt returns with that text in the line.
- A question during a turn (a gate approval, a picker, aw's reload or manifest approval) hides the row and the queued lines and takes every key; once it is answered, the row comes back with its text.

### Approvals
- Asked inline when a gate asks the user:
  ```
  ? Allow write_file?
      path = "src/lib.rs"
    [y] yes  [n] no  [a] always, every write_file call this session
  ```
- Single keypress for `y` and `n`; Enter takes the highlighted default (no). `a` takes effect only after Enter (`a: press Enter to confirm, any other key to go back`, naming the key and not repeating the label), so a key typed ahead cannot give it; any other key returns to the question. A gate marks such an answer with the question extension `aw.confirm`. "Always" applies to every later call of that tool from the same caller (the driver, or the hook the question names) for the rest of the session, whatever the arguments, and its label says so. It holds for the tool as offered when the user answered: the default gate remembers the tool's description and input schema with the answer and asks again when either differs, since a gate is not told when the tools change. Keys typed before a question was shown do not answer it: the chat's input row has already taken them as text, and where nothing reads the terminal (startup, a one-shot run at a terminal) aw discards what was typed whenever a hook writes to the terminal, and before it draws a question of its own (`security.md` rule 23). So in a one-shot run at a terminal, text typed ahead for the shell is lost once the agent prints. Ctrl-C typed ahead still interrupts.
- The default gate includes the call's arguments and, for a hook call, its source. Program arguments are shell-quoted, shell commands shown as commands, other arguments as named values; controls and invisible characters are escaped. Long values and nested structures are truncated. An interactive truncated preview offers `e` to expand unless that key is already a choice. A shell `command` and a program's `args` are never replaced by a summary such as `<base64, 3.5 KB>`; other binary-like values are summarized in the preview and written out, escaped, in the full view, so the user can always read what they approve. Only call name and arguments are displayed, not configuration, environment or host-resolved secrets; arguments may themselves contain sensitive data.
- `--approval` (the default gate's setting `mode`) picks how that gate decides for one run. In every mode the host still consults the gates for each call, and other gates still decide for themselves.

  | Mode | A tool in `allow` | Any other call |
  |---|---|---|
  | `ask` (default) | runs | is asked about, as above |
  | `allowlist` | runs | is refused with `only tools in the gate's allow list run (approval mode allowlist)`, shown and told to the model like any refusal |
  | `allow-all` | runs | runs |

  - `allow-all` logs one warning, at the first call: `approvals are off (approval mode allow-all): tool calls run without asking`.
  - "Always" answers are read and written only in `ask`.
  - The mode is fixed when the session starts: no slash command changes it, because a hook granted `terminal` can run slash commands and could turn approvals off without a question. A change of `mode` in the manifest is a gate change, which widens (`security.md` rule 23).
  - It covers tool calls only. The host's own questions about a widening reload or manifest edit are asked in every mode, and refused without a chat (AW0230).

### Interrupts and exit
- An answer the model cuts short (its events end without a stop or an error, and nobody pressed Ctrl-C) fails the turn, as a provider's error does. In a chat the text that arrived stays, on screen and in the conversation, none of its tool calls run, and the turn ends with the line `error: the model's answer ended early`; the terminal state is error, and queued messages come back into the input line as below. A turn in which the user pressed Ctrl-C before the answer was over is interrupted, never failed. A one-shot run ends with the same message as AW0204 (exit 1); the text that arrived is on stdout only when stdout is a terminal, as for any failed completion.
- Ctrl-C while the agent works stops the current turn, keeps what was produced, shows a dim `interrupted`, and returns to the prompt. With the turn's input row open, Ctrl-C with text in the row only clears the text and the turn goes on; Ctrl-C at an empty row, or at a question, stops the turn. A second Ctrl-C within two seconds of the one that stopped the turn exits; no `Press Ctrl-C again` hint is shown during a turn.
- Ctrl-C during a tool call stops the call at once: its live lines vanish, its line ends `✗ interrupted` with the time it ran, the host kills the processes the call started (`security.md` rule 5), and the turn stops without asking the model again. The default driver records the call's result as `[interrupted by the user]` and each later call of the same model message as `not run: the turn was interrupted`, none of them started. Queued messages come back to the input line as below.
  ```
  ✗ shell cargo test  interrupted · 12s
  ```
- When Ctrl-C stops a turn, or the turn fails, the messages still queued come back into the input line as editable text: the next prompt starts with the text typed and not sent, then each queued message, oldest first, on lines of its own, then anything sent after the stop, the cursor at the end. From the stop on, the driver can no longer take them, and nothing more goes out until the user presses Enter, which sends the whole line as one message. Messages the driver already took are part of the conversation and do not come back. The restored text takes the place of any suggestion.
- Ctrl-C on an empty prompt shows `Press Ctrl-C again to exit`; a second within two seconds exits. Ctrl-D exits.
- When the terminal is gone (its window was closed, or the connection to it ended), aw never waits for it again. A chat's input is then over, as at Ctrl-D: an open question takes its default (a gate's call and a change to approve are declined, a picker chooses nothing), a running turn stops as at Ctrl-C and the model is not asked again, what the turn produced is kept, queued messages and typed text are lost, and aw exits with code 0. The session can be resumed. In a one-shot run a question nobody can answer any more is AW0501 (exit 2), as without a terminal from the start; aw's own setup pickers end with AW0226 (exit 1), with nothing saved, and the trust question is declined. `SIGHUP` alone, with the terminal still there, is a reload and ends nothing.
- On exit, one dim line with the session id, so the session can be found in the aw home and resumed: `session 0193f3c2-…`, and ` (resumed)` after it for a session that was. When the session made a fork, a second dim line names it: `fork proj-fork-1`.

### Resuming
- `--resume <id|last>`, on `aw` and `aw run`, carries on an earlier session, also with `-p`, piped input and `-s`. `<id>` is a session's id or a prefix of at least 8 characters that only it has. `last` is the most recently used session of the selected manifest that ran in the current directory and has a message.
- aw never starts a new session when it cannot resume: no match is AW0409 (exit 4), several matches AW0508, which lists them, a manifest named that is not the session's AW0509, naming both, an unknown record version AW0155, and a session another aw runs AW0221.
- Directories given with `--add-dir` are not kept in the session's record: the resumed run has those of its own command line.
- Before the prompt, in this order, each line only when it applies but the first. All are dim but the warning:
  ```
  resumed session 0193f3c2-…, 14 messages
  warning: this session has saved "always" approvals (gate); a new session starts without them
  the driver changed since this session last ran
  this session last ran in ~/src/a and now runs in ~/src/b
  ```
  The warning names each hook that joins only `gate` and has stored state. It says what is stored, not what the gate will do with it: the default gate uses the answers only in approval mode `ask`.
- `aw ls --sessions` lists the sessions that can be resumed, the most recently used first: id, manifest, directory, when it was last used (UTC, to the minute), and `in use` when another aw runs it. `--json` gives `{"sessions": [{"id", "manifest", "directory", "last_used", "in_use"}]}`.

### Non-interactive runs
- `aw run -p "…"` runs one prompt to completion and exits.
- Piped stdin is read as the prompt.
- Without a terminal, only the final assistant text is written to stdout; tool activity goes to stderr as plain lines. Approvals that need an answer fail with exit code 2 unless the manifest's gates decide on their own, as the default gate does with `--approval allowlist` or `allow-all`.

### Stdio mode
- `aw -s` (`--stdio`, also on `aw run`) serves the agent to a program over stdin and stdout, instead of to a person. It runs a live session until stdin ends, Ctrl-C or SIGTERM, each a clean exit with code 0 once the session has ended; a turn in flight is interrupted first, so the protocol hook can end its response. A failed turn does not end the session.
- `-s` with `-p` is a usage error (AW0500): `-s/--stdio cannot be given with -p/--prompt`. A one-shot run is `-s` with one line on stdin.
- The manifest names the hook that speaks the protocol, with `permissions = { stdio = true }`; `aw-openresponses` speaks Open Responses. Only that hook writes stdout, one line at a time; without one, stdout stays empty.
- There is no chat: no line editor, status lines, spinner, colour or terminal state. Hooks' terminal writes go to stderr, terminal reads see the end of input, and key reads are unavailable. Approvals of a widening reload or manifest edit are refused (AW0230); gate questions go to the prompt stack.
- aw's own output on stderr (errors, warnings, notices, the fork line and the closing lines) is JSONL: one record per line, `{"time", "level", "hook": "aw", "message", "fields": {…}}`, where an error's fields hold `code`, `help`, `location` and `causes`. Usage errors, found before the session starts, are printed as prose.
- The first run's setup and onboarding are skipped.

## Files and locations

- The aw home is `$AW_HOME`, else `~/.aw` if it exists, else the XDG base directories (`config`, `cache`, `data`, `state`).
- `aw ls` lists the named manifests, each with its path; a fork's line ends with a dim `forked from ~/src/proj/aw.toml`, from its `[aw] forked_from`. `--json` gives each `{"name", "path", "forked_from"}`, `null` for a manifest that is not a fork or that aw cannot read.
- Named manifests live in `manifests/<name>.toml` with `<name>.lock` beside them. A project's `aw.toml` keeps its `aw.lock` beside it.
- Manifest selection, first match wins: `-m, --manifest <path>` → `aw run <name>` → `$AW_MANIFEST` (path or name) → `./aw.toml` → `manifests/default.toml`.
- Session state, logs, plugin data (`<data>/plugins/<name>`) and the cache live in the aw home. Each location can be moved with a flag (`--state-dir`, `--data-dir`, `--cache-dir`, `--log-file`), then an `AW_*` variable, then `[aw.paths]` in the manifest, except the cache: a manifest cannot move it (`[aw.paths] cache` is AW0102), because aw runs the compiled code in it natively.
- Each session lives in `sessions/<id>/` in the state directory: its conversation, its hooks' state, its lock and its record `session.json`, which `--resume` and `aw ls --sessions` read (`docs/06-wit-interfaces.md`). The record names the manifest, so `--resume <id>` needs no selection; naming another manifest is an error.
- A manifest aw picked up without being told to (`./aw.toml`, or a path in `$AW_MANIFEST`) is approved before anything of it is fetched, written or run. The first time, aw prints what it adds to the defaults and its text, and asks:
  ```
  ? aw has not run ./aw.toml before. It is not one you chose with -m, and it decides what the agent can do:
    ▲ shell: process sh (new)
      notes: joins context (new)

  +[[hook]]
  +name = "shell"
  ...

  ? Trust this manifest?  [y/N]
  ```
  The answer is a whole line: `y` or `yes` approves, anything else declines with AW0153 (exit 2). An approved manifest is not asked about again until it changes in a way a reload would call widening (`./aw.toml changed since you approved it. These changes widen what the agent can do:`). Without a terminal (`-p` with piped input, `--stdio`) an unapproved one is AW0152 (exit 2) and nothing runs. `-m`, `aw run <name>` and the default manifest never ask. Control, escape and invisible characters in this prompt and in the reload prompt are written as escapes (`\u{1b}`). What was typed before the question was shown is discarded.
- `aw update` asks the same question before it fetches anything, with the same errors. `aw check` never asks and never fetches an unapproved manifest: it lists the hooks as written with `not fetched` for a digest, warns `<path> is not approved, so its components were not fetched or checked: N hooks as written. Run `aw trust` to read and approve it, or check it in full with -m <path>`, and exits 0; `--json` carries `"approval": "not-approved"`. For an approved one the last line ends in `approved` and the JSON says `"approval": "approved"`; a manifest the user chose has no `approval`.
- `aw trust [-m PATH]` shows the question for the manifest and runs nothing: yes records the approval (`✓ ./aw.toml is approved: aw runs it without asking until it widens`), no is AW0153, an already approved manifest says `./aw.toml is already approved as it is`. `--yes` approves without asking, the only way without a terminal (else AW0152). `--forget` removes the record (`./aw.toml is no longer approved: aw asks before it runs it again`, or `./aw.toml was not approved; nothing to forget`) and conflicts with `--yes`.
- A hook that may start programs and names a `file` of MCP servers has the file in the question: `▲ mcp: mcp servers from .mcp.json: memory: npx -y memory (new)`, one line per server, `(changed)` when the file's contents differ from what was approved. A reload that finds only such a file changed (`/reload` with the manifest as it runs) asks under `A file the manifest names changed. It decides what a hook starts:`, and a no is answered `the changed file was not approved; its hook does not start with it`. A hook that would start with an unapproved file is not started: `hook `mcp` was not started: the contents of .mcp.json, which decide what it starts, are not those you approved` (AW0238), with the fix `/reload`.
- Nothing is written next to a manifest except its lock file.
- A manifest may say which aw it needs with `[aw] requires = ">=0.2"`. An aw that does not meet it, or that does not know the file's `manifest` version, stops with one error saying to update aw (AW0117, AW0103) before it reports any field it does not know.

## Help text

- `aw --help` fits on one screen: the five most-used commands first, then the rest.
- Every command's help starts with one sentence, then usage, then flags, then one or two examples.
- Flags use `--kebab-case`; boolean flags have no value; every flag with an environment variable shows it.
- `--message` and `-p` take free text: the argument after them is always their value, also `--help`, `-p`, `--` or `- fix the tests`. The value of any other flag cannot start with `-` unless it is written with `=`.
- Bare `aw` is `aw run`, so the flags of `aw run`, its manifest's hooks' flags included, mean the same before the word `run` as after it: `aw --add-dir ../api run work`. One that may be given once is a usage error when it is on both sides, and `--add-dir` keeps every value in the order typed. Before any other command they are the unknown-flag usage error for that command, as after it. Another command takes its own flags only after its name; one written before it (`aw --json check`) is refused with the fix `aw check --json`. A flag every command takes may come before any command or after it, and on both sides follows the rules of one side: it is repeated, and `-v` counts each time.
- Flags a manifest's hooks declare (settings, such as `--model`) apply to `aw` and `aw run` only. `aw --help` and `aw run --help` list them after aw's own, under "From your manifest:", each with its doc, its choices and the hook that declares it; they come from the components' metadata (local files, the cache, or the published table for default components), so an uncached registry component adds none until it is fetched. A switch (`bool`) takes no value, or `--flag=false`. A flag's value is checked against its type before anything starts (AW0138), and a flag no hook declares is the unknown-flag usage error. The flags are those of the manifest the line selects, wherever its name is: in `aw run --fast work`, `work` is the name when its manifest says `--fast` is a switch. A word that is the flag's value by the manifest selected without a name is that value, so `aw run --model work` asks for the model `work`.
- `--append-system` (the default context hook's setting `append_system`) adds text after the system prompt for one run. It comes after that hook's own prompt and the text of the context hooks below it. A context hook above it that adds text after the ones below, as `aw-skills` and `aw-openresponses` do, still comes later, so text that changes during a session stays at the end.
- `--add-dir <DIR>`, on `aw` and `aw run`, gives the run another directory; it can be given more than once, and every value counts, in order. The hooks whose entry grants `{add-dir}` get the directories, with that grant's mode (`security.md` rule 2). A directory that does not exist is AW0404 (exit 4) and names the flag; a manifest in which no hook takes the flag is AW0162 (exit 2), with the line to add. `aw check`, and the questions of rules 23 and 26, show the grant as `fs any directory given with --add-dir (read-write)`, with the flag or without it.
- `aw --version` (`-V`) prints `aw <version>`; like every flag it comes from the catalogue.
- A command line aw cannot read is AW0500 with one sentence naming what is wrong (an unknown command or flag, a missing value or argument, a value outside its choices, listing them) and a fix pointing at `aw --help` or the command's own help. The parser's own words are never shown.
- `docs/07-command-reference.md` lists every environment variable aw reads, from the catalogue.
