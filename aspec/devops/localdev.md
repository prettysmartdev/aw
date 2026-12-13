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
| `make docs` | Regenerate `docs/07-command-reference.md` and `docs/08-error-reference.md` from the catalogue |
| `make release VERSION=vX.Y.Z` | Release from the prepared `release/vX.Y.Z` branch to a published, verified release; run it again to resume (see `cicd.md`) |
| `make release-status VERSION=vX.Y.Z` | Report how far a release has got |

`cargo xtask <task>` runs the repository's own tooling: `wit-check`, `layers`, `skills` (checks `plugin.json` and each skill's shape and links, and compiles every Rust block of `skills/` and `docs/` as its own crate for `wasm32-wasip3` against the checkout's `aw-sdk` and providers, offline, with the guest toolchain and lock file; a block that cannot compile is fenced `rust ignore: <reason>`), `published` (writes the published-components table from a guest build), `sync` (checks what the host copies from the guest: the default model components' setup presets in the published-components table, the toolchain channel and `aw-sdk` version `aw new` scaffolds; `--write` rewrites the presets; `make test` runs it). The release command and its helpers are shell scripts in `scripts/`, run by `make release` and the release workflows. Workflows are checked with `actionlint`.

## Running a local build
- `cargo run -p aw -- <args>` runs the host.
- `AW_HOME=$(mktemp -d) cargo run -p aw` gives a clean first-run experience without touching the real aw home.
- `AW_DEV_COMPONENTS` points aw at a directory of locally built components, which replace the published defaults and the components `aw init` writes into new manifests; setup reads the model presets from their metadata instead of the published table. The repository's `.cargo/config.toml` sets it to `target/wasm32-wasip3/release` for `cargo run` and `cargo test`, so `make guest` followed by `cargo run` exercises local changes on both sides. Local defaults are not pinned, so rebuilding them needs no `aw update`.
- A build whose published-components table has no digests has nothing to fetch, so it uses the components `make guest` built in the checkout it was built from: `make build guest` followed by `target/debug/aw` works without setting anything. Without them it refuses to fetch from the registry and says to set `AW_DEV_COMPONENTS`.

## Conventions
- Never read or write the developer's real aw home from tests or tools; use a temporary `AW_HOME`.
- Never require network access for `make check`. Provider tests use recorded transcripts; registry tests use the loopback fake registry in `aw-test`, which serves manifests and blobs, Range requests, token challenges and injected faults.
