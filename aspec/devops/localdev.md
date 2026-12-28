# Local development

## Toolchains
- Host: the stable toolchain in `rust-toolchain.toml`, pinned to an exact version so a tag always builds with the same compiler. Raise it by pull request.
- Guest: the toolchain in `guest/rust-toolchain.toml`, with the `wasm32-wasip3` target and `rust-src`. `make setup` installs both.

## Dev tools
`wasm-tools`, `cargo-nextest` and `cargo-deny` are pinned to exact versions, so a new upstream release cannot change a build or a check unseen. `make setup` and CI install the same ones. To raise a version, change it in both places in one pull request: the `*_VERSION` variables at the top of the `Makefile`, and every `tool: name@version` in `.github/workflows/` (`ci.yml`, `nightly.yml`, `release.yml`). `cargo-bloat`, which only the nightly size report uses, is pinned in `nightly.yml` alone. The version must be one the pinned `taiki-e/install-action` knows, so raise that action first if it is not (`cicd.md`). That action does not know `actionlint`: `scripts/install-actionlint.sh`, which `make setup` and CI's `lint` job run, pins its version and the checksum of each platform's archive.

## Make targets

| Target | What it does |
|---|---|
| `make setup` | Install toolchains, targets and dev tools (`wasm-tools`, `cargo-nextest`, `cargo-deny`, `actionlint`) at pinned versions |
| `make build` | Build the `aw` binary (debug) |
| `make guest` | Build every component in `guest/components/` to `target/wasm32-wasip3/` |
| `make test` | Unit, component and end-to-end tests (no network): `test-host` and `test-extra` |
| `make test-host` | Build the components, check `cargo xtask sync`, run the host tests |
| `make test-extra` | Host doctests and the guest's native tests, which nextest does not run |
| `make test-archive` | Build the host tests into `target/tests.tar.zst`, as CI does |
| `make test-shard SHARD=k/N` | Run partition `k` of `N` of that archive, as a CI shard does (needs the components built and the archive made at this checkout path) |
| `make lint` | `lint-static` and `test-extra` |
| `make lint-static` | `actionlint` on the workflows, `cargo fmt --check`, `clippy -D warnings` (host and guest), WIT, layers and skills checks |
| `make check` | `lint` and `test`, running `test-extra` once: the PR checks, run before every push |
| `make install` | Build a release build of `aw` and install it to `~/.local/bin`, replacing a dev build |
| `make dev` | `make guest`, then install a dev build of `aw` to `~/.local/bin`, replacing a release build, and copy the components to where the dev build loads them (see below) |
| `make docs` | Regenerate `docs/07-command-reference.md` and `docs/08-error-reference.md` from the catalogue |
| `make release VERSION=vX.Y.Z` | Release from the prepared `release/vX.Y.Z` branch to a published, verified release; run it again to resume (see `cicd.md`) |
| `make release-status VERSION=vX.Y.Z` | Report how far a release has got |

`cargo xtask <task>` runs the repository's own tooling: `wit-check`, `layers`, `skills` (checks `plugin.json` and each skill's shape and links, and compiles every Rust block of `skills/` and `docs/` as its own crate for `wasm32-wasip3` against the checkout's `aw-sdk` and providers, offline, with the guest toolchain and lock file; a block that cannot compile is fenced `rust ignore: <reason>`), `published` (writes the published-components table from a guest build), `sync` (checks what the host copies from the guest: the default model components' setup presets in the published-components table, the toolchain channel and `aw-sdk` version `aw new` scaffolds; `--write` rewrites the presets; `make test-host` runs it). The release command and its helpers are shell scripts in `scripts/`, run by `make release` and the release workflows; `crates/xtask/tests/release.rs` tests their failure paths offline, with a stand-in `oras` and scripted answers. `crates/xtask/tests/mac_runner.rs` does the same for `scripts/mac-runner.sh`, which manages the self-hosted macOS runner (`cicd.md`), with stand-ins for `tart`, `curl`, `security` and `launchctl`. `make lint-static` checks the workflows with `actionlint`, without its optional `shellcheck` and `pyflakes` checks, so the result is the same on every machine.

## Running a local build
- `cargo run -p aw -- <args>` runs the host.
- `AW_HOME=$(mktemp -d) cargo run -p aw` gives a clean first-run experience without touching the real aw home.
- `AW_DEV_COMPONENTS` points aw at a directory of locally built components, which replace the published defaults and the components `aw init` writes into new manifests; setup reads the model presets from their metadata instead of the published table. The repository's `.cargo/config.toml` sets it to `target/wasm32-wasip3/release` for `cargo run` and `cargo test`, so `make guest` followed by `cargo run` exercises local changes on both sides. Local defaults are not pinned, so rebuilding them needs no `aw update`.
- A build whose published-components table has no digests has nothing to fetch, so it uses the components `make guest` built in the checkout it was built from: `make build guest` followed by `target/debug/aw` works without setting anything. Without them it refuses to fetch from the registry and says to set `AW_DEV_COMPONENTS`.

## The dev build
`make dev` installs a dev build: an optimised build with the `dev` feature of the `aw` crate, which it passes down to `aw-cli`, `aw-command` and `aw-data`. The feature only sets `ProcessEnv::dev_build`; every difference below follows from that value, so tests set it on a `ProcessEnv` instead of building with the feature. A build without the feature, including `make install`, `cargo run` and every test binary, behaves exactly as a release.

A dev build differs from a release build in three ways, and in nothing else:
- **Components.** It loads aw's own components from `dev-components/` in the cache (`$AW_CACHE_DIR`, else the aw home's cache), beside the fetched components in `blobs/`. `make dev` builds them with `make guest` and copies them there with `cargo xtask dev-components`, replacing those already there. `AW_DEV_COMPONENTS` still wins when set. `aw cache clean` leaves the directory alone. As with `AW_DEV_COMPONENTS`, local components are not pinned, so rebuilding them needs no `aw update`.
- **Manifest.** When nothing else chooses one, it uses `manifests/dev.toml` in the aw home instead of `manifests/default.toml`, and first-run setup and `aw init` write `dev.toml`. `-m`, a name, `$AW_MANIFEST` and `./aw.toml` still come first. A dev build therefore never changes the agent a release build runs.
- **Banner.** Every command that uses or creates a manifest (`run`, first-run setup, `init`, `add`, `check`, `update`) first prints `aw dev: <manifest path>` on stderr as an info line, so a dev build is never mistaken for a release. The line goes to stderr, so `--json` output and `aw -s` stay clean.

## Conventions
- Never read or write the developer's real aw home from tests or tools; use a temporary `AW_HOME`.
- Never require network access for `make check`. Provider tests use recorded transcripts; registry tests use the loopback fake registry in `aw-test`, which serves manifests and blobs, Range requests, token challenges and injected faults.
