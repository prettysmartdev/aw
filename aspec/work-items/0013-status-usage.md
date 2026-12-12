# Work Item: Feature

Title: aw-status-usage: provider, model, usage, cost and context fill in the status bar
Issue: https://github.com/prettysmartdev/aw/issues/12

## Summary
- A new published component, `aw-status-usage` (`aw:status-usage`), keeps one status line under the input from the first answer on: `anthropic · claude-fable-5-2`, and with its usage switched on, `anthropic · claude-fable-5-2 · 41.2k in / 5.2k out · cache 2.9k · $0.06 · ctx 18%`. It is not a default: the user adds it, granted `status = 1` only, so the status stays clean for those who want it so. The usage fields are off unless config sets `show_usage = true` or `/show-usage` switches them on for the session; the provider and model always show. `/usage` shows the totals per model and the context fill, and `/set usage.fields [...]` changes the usage fields from the next turn.
- Model hooks name their provider in usage (`aw.provider`), and list context windows and prices in `models()` where the backend gives them (`aw.context-window`, `aw.pricing`); the SDK reads and writes all three.

## User stories

### User story 1
As a: user

I want to:
see which provider and model answered, what the session has used and cost, and how full the context is

So I can:
notice an expensive session or a full context before it bites.

### User story 2
As a: user

I want to:
set prices, print a line per turn, the totals per model at the end, or a JSONL record per answer

So I can:
account for sessions whose provider reports no cost, and keep the numbers.

### User story 3
As a: hook author

I want to:
report the provider, context window and prices from my model hook with `Usage::with_provider`, `ModelInfo::with_context_window` and `ModelInfo::with_pricing`

So I can:
have the status line work with my backend.

## Implementation details
- Component `guest/components/aw-status-usage` (kind `output`, middleware): `render` passes the stream on through a channel while it reads it and records the completion's last `usage`; `notify` times turns (`turn-start`, `turn-end`), counts tool calls (`tool` started) and prints the session summary (`session-end`), always passing the event on. Modules: `totals` (per `(provider, model)` arithmetic, cost precedence, context fill), `catalog` (config `prices` and `context_windows` over what `models()` listed, with dated ids taking their alias's entry), `format` (the line, `k`/`M` counts, costs, the turn and session summaries).
- Commands and settings (through #17's registry): `#[aw::commands]` exports `/usage`, which answers `done(text)` with `format::session_summary` and `format::context_summary` from the state, so it needs no grant; `show_usage` is a `runtime` `bool` setting with `command = "show-usage"`, default `false`, so `/show-usage` alone toggles it (#17's toggle for `bool` setting commands); `fields` (`tokens`, `cache`, `cost`, `context`; the provider and model are not fields, they always show) is a `runtime` `json` setting (`#[derive(aw::Settings)]`; there is no list setting type), so `/set usage.fields ["tokens", "cost"]` re-creates the instance at the turn boundary and the totals carry over in state. An invalid list fails the re-creation and keeps the old fields, as for any setting.
- State: `totals` (`Totals`, per `(provider, model)`, and the last completion) and `models` (what `model.models()` answered, asked lazily once, after the first completion has streamed; empty when it failed or is unsupported). The turn's own counters live in the instance: instances are re-created only at turn boundaries.
- Cost: the provider's when every completion of a model reported one; else an estimate from prices (config `prices`, then `aw.pricing`), shown `~$0.06`; else left out. Across models the least sure wins.
- Context fill: the last request's `input + cache-read + cache-write` over the window of its model (config `context_windows`, then `aw.context-window`).
- Contract (no new WIT version): `usage.input-tokens` is documented as input neither read from nor written to the cache, as Anthropic reports it; `aw-provider-openai` now subtracts `cached_tokens` from `prompt_tokens`. `aw.provider` in `usage.ext`; `aw.context-window` and `aw.pricing` in `model-info.ext` (`wit.md` rules 2 and 9, `docs/wit.md`).
- SDK: `Usage::{with_provider, provider}`, `ModelInfo::{with_context_window, context_window, with_pricing, pricing}`, `aw::Pricing`.
- Providers: `aw-provider-anthropic` sets `aw.provider = "anthropic"` and lists `max_input_tokens` as the context window. `aw-provider-openai` takes the provider from `Options::provider` (config `provider`, which the Ollama preset sets to `ollama`), else `openai`, `ollama` or the server's host; it lists `context_length`/`context_window` and OpenRouter-style per-token `pricing`, and reads a reported `usage.cost`.
- Host (L0 only): the published-components table lists `status-usage`, with its settings, so `/show-usage` and `--help` know it before download. It is not in the defaults, so no default hook holds a status grant and `DefaultHook` keeps no status field. Test support: the fake APIs answer the model list apart from completions; test cases' `render` takes a `usage`.

## UX
- The line, its colours and the summaries are in `cli.md` (Status lines) and `docs/chat.md`. A refused status line or summary is reported by the host as usual (AW0222, AW0223) and not retried; a JSONL file that cannot be written is logged once at `warn`.
- No new error codes.

## Security
- The component asks for `status = 1` and nothing else (rule 16); no default holds a status grant. Summaries need a manifest `terminal` grant and the JSONL file an `fs` grant; nothing widens either.
- `models()` runs in the model hook with that hook's own grants, the same call setup makes; the usage hook gets no network.

## Edge cases
- No model entry, or a stack that cannot list: `models()` is unsupported, `ctx` comes only from config, cost only from what providers report.
- `models()` failing: asked once, the failure logged at `debug`, `ctx` left out.
- Mixed models (a router, a fallback, `/model`): totals per `(provider, model)`; the line names the latest and sums all.
- An interrupted completion without usage adds nothing; a completion reporting cost for some models and not others shows an estimate only if every unreported model has prices.
- The status grant removed: the first refusal stops further attempts for the instance.

## Tests
- Unit (guest, native): totals arithmetic, cost precedence, context fill, counts with `k`/`M`, cost and duration formats, each field's omission, colours by fill, turn and session summaries, catalog precedence and alias matching, provider naming and OpenAI cached-token normalisation, OpenRouter-style model info, SDK ext helpers.
- Component (`crates/aw-test/tests/usage.rs`): `/usage` and `/set usage.fields` in a chat (the line changes from the next turn and keeps both turns' totals); `/usage` before and after a completion and `/set hook.fields` in the harness, the totals surviving re-creation; Anthropic recorded stream with cache writes and reads; OpenAI with cached and reasoning tokens; a reported cost; a session switching models (per-model state and summary); `models()` failing; no status grant; the hook alone in the harness (no model hook); JSONL with and without a grant; test case `aw-status-usage/tests/line.toml`.
- Component: with `show_usage` off the line is provider and model only; `/show-usage` switches the usage on, then off, from the next turn.
- End-to-end (PTY): with the hook added and `show_usage = true`, the line appears under the input after the first turn and updates after the next.

## Documentation
- `docs/chat.md` (The status line, `/usage`), `docs/manifest.md` (defaults and settings), `docs/wit.md` (namespaced `ext` keys, usage tokens), `docs/writing-hooks.md`, skills `aw-output-hooks` (a status-line middleware), `aw-model-hooks`, `aw-hook-testing` (case `usage`).

## Not done
- No built-in price tables: neither provider's API lists prices, so cost is estimated only from config `prices` or a backend that lists them.
