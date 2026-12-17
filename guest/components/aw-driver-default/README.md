# aw-driver-default

The default driver reads a user message, asks the model for a completion,
runs any tool calls, and repeats until the model answers without tools.
`max_steps` limits the completions in one turn (default: 100).

While a tool runs, its live output and progress go to the output stack
only, never into the conversation. Ctrl-C during a tool call stops it: the
call's result is `[interrupted by the user]`, every later call of the same
model message is recorded as `not run: the turn was interrupted` without
starting, and the turn ends as it does when a completion is interrupted.

The `queued` setting decides when messages submitted during a turn enter
the conversation:

- `between-steps` (default): after tool results are saved, take waiting user
  messages and append them before the next completion. A completion with
  no tool calls ends the turn; remaining messages start later turns.
- `next-turn`: leave waiting messages in the input queue. Each is read as
  a separate turn through the input hook.

Set it in the driver's manifest entry:

```toml
[[hook]]
name = "driver"
replace = true
path = "components/aw_driver_default.wasm"
config = { queued = "next-turn", max_steps = 100 }
```

The setting is declared `runtime` with a `/queued` command, but aw keeps a
driver's settings fixed for the session (the driver runs the whole session),
so the command is not offered and `/set` does not list it: set `queued` in
the config. The driver reads the policy after each `input.next` returns and
keeps it fixed throughout the turn, so it is ready for run-time changes if
aw ever applies them to a driver.

The input hook leaves queued slash commands, and everything after them,
for the turn boundary. Open Responses input always leaves later requests
for separate responses, regardless of this setting.
