# Local development

## Toolchains
- Host: the stable toolchain in `rust-toolchain.toml`.
- Guest: the toolchain in `guest/rust-toolchain.toml`, with the `wasm32-wasip3` target and `rust-src`. `make setup` installs both.

## Make targets

| Target | What it does |
|---|---|
| `make setup` | Install toolchains, targets and dev tools (`wasm-tools`, `cargo-nextest`) |
| `make build` | Build the `aw` binary (debug) |
| `make guest` | Build every component in `guest/components/` to `target/wasm32-wasip3/` |
| `make test` | Unit, component and end-to-end tests (no network) |
| `make lint` | `cargo fmt --check`, `clippy -D warnings` (host and guest), WIT validation |
| `make check` | `lint` and `test`: the PR gate, run before every push |
| `make install` | Build release and install `aw` to `~/.local/bin` |
| `make release` | Cut a release (see `cicd.md`) |

## Running a local build
- `cargo run -p aw -- <args>` runs the host.
- `AW_HOME=$(mktemp -d) cargo run -p aw` gives a clean first-run experience without touching the real aw home.
- Default components resolve from `target/wasm32-wasip3/` in debug builds, so `make guest` followed by `cargo run` exercises local changes on both sides.

## Conventions
- Never read or write the developer's real aw home from tests or tools; use a temporary `AW_HOME`.
- Never require network access for `make check`. Provider and registry tests use recorded transcripts and a local registry.
