# aw

aw (agent-wasm) is a tiny agent harness whose whole agent loop is made of WASI 0.3 components, loaded, linked and sandboxed by a minimal Rust host. These instructions apply to the whole repository; a nested `AGENTS.md` takes precedence inside its directory.

## The spec is the source of truth

Every decision (architecture, behaviour, security, UX, tests) is governed by `aspec/`. Read the relevant documents before writing or changing code, and keep the code consistent with them. If an issue, a comment or existing code conflicts with `aspec/`, follow `aspec/` and point out the conflict. If `aspec/` itself needs to change, change it in the same pull request and say why.

| Concern | Spec |
|---|---|
| Purpose, languages, personas | `aspec/foundation.md` |
| Architecture, layers, where code goes | `aspec/architecture/grand-architecture.md` |
| WIT contracts | `aspec/architecture/wit.md` |
| Security rules | `aspec/architecture/security.md` |
| CLI, chat and error UX | `aspec/uxui/cli.md` |
| Local development | `aspec/devops/localdev.md` |
| Testing | `aspec/devops/testing.md` |
| CI/CD and releases | `aspec/devops/cicd.md` |
| Issue template (GitHub issues) | `aspec/work-items/0000-template.md` |

## Rules you must not break

1. **Minimal core.** Anything that can be a component is a component in `guest/components/`. Never add model-provider code, MCP, tool implementations, gate policy, chat rendering or loop logic to the host.
2. **WIT is the only contract.** Host crates (`crates/`) never depend on guest crates (`guest/`), and guest crates never depend on host crates.
3. **Layers depend downward.** `aw-data` (L0) ← `aw-engine` (L1) ← `aw-command` (L2) ← `aw-cli` (L3) ← `aw` (L4). A lower layer never imports a higher one; it takes a trait the higher layer implements.
4. **Frontends present; they never decide.** No validation, defaults or error text in `aw-cli`. Commands and flags come only from `CommandCatalogue`.
5. **Deny by default.** No change may grant or widen a component capability except an explicit manifest grant. Follow every rule in `aspec/architecture/security.md`.
6. **WASI 0.3 only.** No WASI 0.2 components, adapters or fallbacks.
7. **Designed errors.** Every user-visible failure is an `AwError` variant with a stable code, exit class and fix, rendered as in `aspec/uxui/cli.md`. No `unwrap`, `expect` or panics on paths reachable from user input or component behaviour.
8. **Ask, don't guess.** If it is unclear where code belongs or an issue leaves a real choice open, ask before implementing.
9. **No `unsafe` by default.** Host and guest workspaces deny `unsafe_code`. An exception takes `#[allow(unsafe_code)]` on the smallest scope and a `// SAFETY:` comment stating the invariant, who could break it and why the safe alternative was rejected. A pull request that adds or changes `unsafe` lists it under "Decisions for review".

## Build and test

```sh
make setup   # toolchains, wasm32-wasip3 target, dev tools
make build   # aw binary
make guest   # default components
make check   # lint + all offline tests: run before every push
make test-archive && make test-shard SHARD=1/3   # one CI test shard (aspec/devops/localdev.md)
```

Tests never touch the real aw home, the network or a live model (see `aspec/devops/testing.md`).

## Working on an issue

1. Read the issue and every `aspec/` document it touches. Work is tracked in GitHub issues, not in the repository.
2. Put each piece in the layer or component `grand-architecture.md` assigns it.
3. Add tests at the right tier, including the failure paths and their messages.
4. Update user documentation in `docs/` to describe the current behaviour. Never write issue-specific docs.
5. Run `make check`.

## Skills

Authoring skills for building aw hooks live in `skills/<name>/SKILL.md` in the [Agent Skills](https://agentskills.io/specification) format and are published as an Agent Plugin. Keep them in sync with `aw-sdk` and the WIT contracts when either changes.

Skills for working on this repository itself live in `.agents/skills/<name>/SKILL.md`, in the same format, and are not published. To release aw, use `.agents/skills/release-prep`: it prepares the release branch and hands over `make release` (`aspec/devops/cicd.md`).
