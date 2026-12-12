# Project Foundation

Name: aw (agent-wasm)
Type: CLI
Purpose: A tiny agent harness whose entire agent loop is made of composable WASI 0.3 components, loaded, linked and sandboxed by a minimal host.

The host is a layered Rust workspace; everything an agent does (the loop, model backends, tools, context, gates, rendering, commands) lives in components that meet the host only through WIT. `aspec/architecture/grand-architecture.md` defines the structure and is the source of truth for every implementation decision.

# Technical Foundation

## Host
Language: Rust (stable)
Frameworks: Wasmtime (component model, WASI 0.3), `wasmtime-wasi`, `wasmtime-wasi-http`, tokio, clap
Guidance:
- One static binary, `aw`, for Linux and macOS on x86_64 and aarch64.
- Idiomatic async Rust in small, single-purpose crates and modules.
- Simple code an intermediate Rust developer reads easily beats clever, concise code.

## Guest
Language: Rust, toolchain pinned in `guest/rust-toolchain.toml`, target `wasm32-wasip3`
Frameworks: `aw-sdk` (over `wit-bindgen`), `serde`, `schemars`
Guidance:
- Components depend on `aw-sdk` and ordinary crates, never on host crates.
- WASI 0.3 everywhere: components use native `async`, `stream<T>` and `future<T>`.

## Contracts
The WIT packages in `wit/` (`aw:hooks`, `aw:host`) are the only interface between host and guests. See `aspec/architecture/wit.md`.

# Best Practices
- Small, simple, modular components, on both sides of the WIT boundary.
- Unit tests for each module's inputs and outputs; component and end-to-end tests for behaviour across crates and across the WIT boundary (`aspec/devops/testing.md`).
- Every user-visible interaction follows `aspec/uxui/cli.md`.

# Personas

### Persona 1:
Name: user
Purpose: runs agents with `aw` in a terminal.
Use-cases:
- starting a first session with nothing but an API key
- interactive chat (`aw`, `aw run <name>`)
- one-shot and scripted runs (`aw run -p "…"`, piped stdin)
- composing agents from published components (`aw init`, `aw add`), and from Agent Plugins (`[[plugin]]`), which bundle skills, MCP servers and aw hooks
RBAC:
- allowed: all
- disallowed: none

### Persona 2:
Name: hook author
Purpose: builds components with `aw-sdk`, by hand or with a coding agent.
Use-cases:
- `aw new`, `aw test`, `aw check`, `aw inspect`
- publishing components as OCI artifacts, and shipping aw hooks inside Agent Plugins (`dev.prettysmart.aw`); publishing plugins to registries is planned

### Persona 3 (planned: #9, #10):
Name: agent publisher
Purpose: packages a frozen aw setup as its own branded agent binary with `awpkg`, or forks one.
Use-cases:
- `awpkg build`, `awpkg inspect`, `awpkg unpack`, `extends`
