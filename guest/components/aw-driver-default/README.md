# aw-driver-default

The default driver reads a user message, asks the model for a completion,
runs any tool calls, and repeats until the model answers without tools.
`max_steps` limits the completions in one turn (default: 100).

While a tool runs, its live output and progress go to the output stack
only, never into the conversation. Ctrl-C during a tool call stops it: the
call's result is `[interrupted by the user]`, every later call of the same
model message is recorded as `not run: the turn was interrupted` without
starting, and the turn ends as it does when a completion is interrupted.

When the model's events end without a stop, the turn fails with `the
model's answer ended early`: the text that arrived is kept, and none of its
tool calls run.

When a session is resumed (`aw --resume`) after aw was killed during a
turn, the driver first records `the session ended before this call finished.
It may have taken effect. Check before you try it again.` for each tool call
without a result, then waits for a message. It runs no call again and does
not send the last message again.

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

The `reload` setting decides when a queued manifest change can apply.
With `next-step` (the default), after saving tool results and taking any
waiting messages, the driver calls `aw::turn::step()`. The host can then
apply a batch that only changes model, context, tools or gate hooks.
With `next-turn`, the driver skips that call. Both modes work with either
value of `queued`.

During a chat, use `/queued next-turn` or `/set driver.queued next-turn`
to change message timing and `/set driver.reload next-turn` to change
reload timing. The driver reads both settings once at the start of each
turn. The built-in `/reload` queues a manifest reload.

The input hook leaves queued slash commands, and everything after them,
for the turn boundary. Open Responses input always leaves later requests
for separate responses, regardless of this setting.
