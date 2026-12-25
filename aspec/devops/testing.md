# Testing

Tests are fast, deterministic and offline. They cover user journeys and failure boundaries at the lowest tier that can prove them.

## Tiers

| Tier | Where | Proves |
|---|---|---|
| unit | next to the code, in every crate; guest crates run natively on the host target | a module's inputs and outputs: parsing, resolution order, error mapping, merging |
| component | the harness (`aw_engine::harness`, used through `aw-test`), in `crates/aw-test/tests/` for the default components and in `aw-engine` | a real `.wasm` component against mock neighbours (a scripted terminal, a fake provider API on loopback): stacking, pass-down, grants, limits, golden transcripts |
| end-to-end | `crates/aw/tests/` | the `aw` binary against fixture manifests in a temporary `AW_HOME`: commands, exit codes, output in plain and terminal modes (pseudo-terminal), first run, and a crate `aw new` scaffolds for every hook kind, built offline and run with `aw test`; and runs killed and started again, or carried on in another aw home, with `aw-journal` and its example service, a process of its own |

## Speed
- Test builds optimise dependencies (`opt-level = 3` for every package but ours, `Cargo.toml`); aw's own crates stay at `opt-level = 0`. Wasmtime and the other crates a test runs are much faster, and what we edit still builds quickly.
- In CI the suite is built once into a nextest archive and run in hash partitions (`make test-archive`, `make test-shard`; `cicd.md`). Keep tests independent of each other and of their order, and split a long test into several rather than let one dominate a shard.

## Rules
- Every user-visible error variant has a test that triggers it and checks its code, exit class and fix.
- Every security rule in `aspec/architecture/security.md` has a test at the boundary it protects (a denied grant, a digest mismatch, a widening attempt, a process outside the allowlist).
- Terminal output is checked with snapshot tests in both terminal and plain modes, with colour on and off.
- Model behaviour is replayed from recorded transcripts (`aw test --record` captures them). No test depends on a live model.
- Tests never touch the developer's home, network or clock without going through the harness.
- Setup lists models through the model hook, so end-to-end tests point every provider's endpoint variable (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `OLLAMA_HOST`) at a fake server or an address nothing listens on.
- A test that kills `aw` does it at a point the protocol fixes, never after a delay: a proxy on loopback kills the process when a named request arrives, before or after passing it on, and never answers that request, so what `aw` had done by then is always the same.
- A program an end-to-end test starts is a binary of `aw-test`, found beside `aw` in the target directory, so the nextest archive holds it.
- A flaky test is fixed or deleted the same week; it is never retried into green.
- No test waits without a bound. End-to-end runs of `aw` are killed after a timeout; a pseudo-terminal test reads aw's output until aw exits, because a process whose terminal output nobody reads may never exit (on macOS the last close of a terminal waits for its output to be read). cargo-nextest reports a test still running after 30 seconds as slow, every 30 seconds, and kills it after five minutes (`.config/nextest.toml`), so a hang fails with its output instead of running into CI's job timeout.
