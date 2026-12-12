# Work Item: Bug

Title: Architecture audit, part 1: security fixes and bugs
Issue: none; from an architecture audit of `main` at 6ead450

## Summary
- The first of three pull requests from the audit. Reading and writing the terminal becomes a grant (`terminal = true`) that the default `input` and `ui` hooks carry, and the host removes every escape sequence but styling and line redraws from what hooks show. Programs no longer start in aw's own directory, compute and memory limits can no longer be dodged with overlapping calls or tables, registry downloads, redirects and token services follow the plain-HTTP-on-loopback-only rule, and a program's environment cannot be used to make it run other code.
- Smaller fixes: harness case `files` stay inside the hook's directory, spans in lines with multi-byte characters, metadata `requires` as a list, layer checks for both workspaces, exhaustive exit classes, `aw check`'s live block, non-interactive `aw init` and config errors that never echo a value.

## User stories

### User story 1
As a: user

I want to:
run hooks from others without them taking over my terminal, starting programs in my working directory or reaching plain-HTTP hosts on the network

So I can:
trust that a hook does only what its manifest entry grants.

### User story 2
As a: hook author

I want to:
ask for the terminal with `#[aw::hook(permissions(terminal))]` and name the aw versions I need with `requires = [">=0.2"]`

So I can:
publish input, prompt and output hooks that `aw add` grants correctly.

## Implementation details
- `aw-data`: `Permissions.terminal`, `Grants.terminal`, the default hooks' grants (`input` and `ui` only), `PermissionRequest::Terminal`, `requires` as a string or a list, and source spans clamped to a character boundary.
- `aw-engine`:
  - `host/terminal.rs` refuses `read-line`, `read-key`, `write` and `write-status` without the grant, with `error.io` naming the grant, and reports the denial once per instance. `get-info` and `interrupted` stay ungranted.
  - `host/text.rs` sanitizes shown text: SGR, `\r` and `ESC [ 2K` stay in terminal text; status and log messages shown to the user keep no escapes.
  - `host/process.rs`: a process without `cwd` runs in the first granted directory, else it is refused; the overlay refuses variables that make a program run other code.
  - `limits.rs`: tables count against the memory cap; the compute budget charges each call with everything the store computes while it is in flight (wasmtime's call hooks do not say which call is running), measured from the oldest call in flight.
  - `oci`: a download is capped at 256 MiB and a larger declared size is refused; credentials go over plain HTTP only to a loopback token service; redirects are refused unless HTTPS or loopback.
  - `harness/case.rs`: `files` keys must be relative and stay inside the directory.
- `aw-command`: new codes, one exhaustive `classify()` for code and exit class, `aw check` lists `terminal`, non-interactive `aw init` grants no files, `aw new` output templates ask for the terminal.
- `aw-cli`: `CheckFrontend::report` ends the live block before printing.
- `xtask layers`: checks the guest workspace too, by name and by path, with dev-dependencies under the same tables (only `aw-test` excepted).
- Guest: `aw-sdk-macros` writes `terminal` and `requires`; `aw-sdk` config errors name the key and the expected type; `aw-output-cli` and `aw-input-stdin` ask for the terminal; `aw-mcp` asks for an `fs` grant.
- WIT: doc comments only (`terminal`, `process`); no type changes.

## UX
- AW0223 (runtime): a hook read or wrote the terminal without the grant. Fix: `permissions = { terminal = true }`.
- AW0224 (runtime): a hook started a program without a working directory and has no `fs` grant. Fix: grant a directory.
- AW0317 (integrity): a registry declares a component larger than 256 MiB. Fix: check the source.
- AW0125 now also covers case `files` keys that are absolute or contain `..`.
- `aw init` without a terminal grants no file access (`aspec/uxui/cli.md`).

## Security
- Rule 1 and rule 16 cover the terminal grant and sanitizing; rule 5 the overlay denylist and the working-directory default; rule 7 tables and overlapping calls; rule 13 redirects, token services and the download cap.

## Edge cases
- A hook that replaces `ui` or `input` gets only its own grants, so it needs `terminal = true` itself.
- A hook that writes every token without the grant is told once per instance, not once per write.
- An overlay variable is matched in any letter case.
- A registry that sends no size is still capped at 256 MiB.

## Tests
- Unit: sanitizer, budget with calls that keep arriving, tables in the memory cap, download cap, plain-HTTP rules, case file paths, multi-byte spans, metadata `requires`, macros, config errors, layer rules.
- Integration: terminal refused once without the grant, process without a directory, overlay denylist, realm over plain HTTP, redirects, `aw check` and `aw inspect` output.

## Documentation
- `docs/capabilities.md`, `docs/manifest.md`, `docs/writing-hooks.md`, `docs/wit.md`, `docs/errors.md`, the skills and `examples/mcp.toml`.
