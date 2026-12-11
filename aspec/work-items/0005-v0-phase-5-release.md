# Work Item: Feature

Title: v0 phase 5: OCI distribution and release
Issue: https://github.com/prettysmartdev/aw/issues/6

## Summary
- aw fetches components from OCI registries (`aw:<name>@<version>`, `oci://…`), pins and verifies them by digest, and shows downloads as one live block. Its own default components are published to `ghcr.io/prettysmartdev` and pinned by each release, and a tag produces static binaries, checksums, a Homebrew formula and a smoke-tested release.

## User stories

### User story 1
As a: user

I want to:
install aw on a clean machine, run bare `aw` and answer the first-run questions

So I can:
chat with an agent whose components all came from the registry, with visible progress and no build step.

### User story 2
As a: agent publisher

I want to:
push my hook to any OCI registry and have others `aw add oci://…` it

So I can:
share hooks the way aw shares its own, with their digests pinned in each user's lock file.

### User story 3
As a: user

I want to:
get a clear error, never a running component, when a registry sends bytes that do not match their digest

So I can:
trust the lock file even over an untrusted network.

## Implementation details
- L0 `aw-data`: `OciReference` and `SourceRef::Oci` (manifest `source`), `RegistryAuth` from `AW_REGISTRY_AUTH`, the generated `published` table, `Components` (`Published` or `Local` from `AW_DEV_COMPONENTS`) behind `Defaults::builtin(env)` and `aw init`'s starter sources, and `RolePaths::blobs_dir`.
- L1 `aw-engine`: `oci::OciClient` (manifest and blob pulls on `reqwest` with rustls; anonymous and token auth; Range resume; three attempts with backoff) and `BlobCache` (`cache/blobs/sha256/<hex>`, `.partial` downloads). `ComponentStore::prepare` is async: it fetches every registry hook concurrently, sharing fetches of one source, then compiles. `FetchObserver` gained `fetching`, `received`, `retrying` and `fetched`. Only manifest entries are locked; defaults are checked against the release table, so rebuilding them no longer trips AW0301. `ComponentStore::fetch` serves `aw add` and `aw inspect`.
- L2 `aw-command`: `prepare` maps observer calls to `Status` (new `StatusKind::Transfer`) and the summary line; `ComponentArg` handles a file or registry source for `add` and `inspect`; `cache` also removes blobs and partial downloads.
- L3 `aw-cli`: the live block keys rows by subject, draws bars and retry notes, pads subjects and cuts rows to the terminal width; plain mode skips transfers.
- `oci-client` was not used: it pulls a second `reqwest` major and `aws-lc`, plus `oci-spec`, `chrono` and `regex`, and its resumable pull needs a known length. The hand-written client is about 700 lines with its tests.
- Release: `cargo xtask published` and `cargo xtask release`, `make release VERSION=x.y.z`, `.github/workflows/release.yml` and `nightly.yml`, the `dist` profile, `packaging/homebrew/`.

## UX
- One live block per `cli.md`, collapsing to `✓ Ready  N fetched, M compiled  T`; without a terminal, a start and a finish line per component and a line per retry.
- New codes: AW0107 (invalid source, usage), AW0128 (`AW_REGISTRY_AUTH` malformed, usage), AW0217 (registry unreachable, runtime; the network error under `-v`), AW0218 (access refused, runtime; fix names `AW_REGISTRY_AUTH`), AW0219 (unexpected status, runtime), AW0311 (digest mismatch or oversized download, integrity), AW0312 (not a component artifact, integrity), AW0313 (build pins no default digest, integrity; fix names `AW_DEV_COMPONENTS`), AW0407 (not in the registry, not found; `aw update` when pinned).

## Security
- Rule 3 now covers release-pinned defaults; new rule 13 (registries are transport: verify before caching, plain HTTP only on loopback, credentials scoped to their registry and its HTTPS token service, redacted in `Debug`). Threads (#20) and code mode (#21) stay in their issues, not the spec.
- No new `unsafe`.

## Edge cases
- A moved tag keeps the locked digest until `aw update`; a pinned digest the registry no longer has is AW0407 with `aw update` as the fix.
- A partial download from an earlier run resumes; a server that ignores Range restarts it; a 416 restarts it from zero.
- Cached bytes that no longer match their digest are discarded and fetched again.
- ghcr.io answers 401 for packages that do not exist, so AW0218's fix says to check the name first.

## Tests
- Unit: reference parsing, credentials, challenges, sizes and rates, row rendering in colour, plain and ASCII, every new error code and fix.
- Component (`aw-engine/tests/fetch.rs`, 13 tests) against the loopback fake registry in `aw-test`: tags, digests, pins, anonymous and private tokens, resume across attempts and runs, retries, tampering, foreign media types, unreachable hosts, shared fetches.
- End to end (`crates/aw/tests/registry.rs`, pty): first run fetches and pins, the second is silent and offline, `aw add` and `aw inspect` of a registry source, tampered, missing, unreachable, private and invalid sources, malformed credentials, and the live block in a pseudo-terminal.
- The README's hook example compiles as an `aw-sdk` doctest. Workflows pass `actionlint` with `shellcheck`.

## Binary size
Measured on x86_64-unknown-linux-gnu at this commit.

| Build | Size |
|---|---|
| `release` (not stripped) | 43.1 MiB, 19.0 MiB of `.text` |
| `dist` (thin LTO, one codegen unit, stripped) | 22.4 MiB (23,514,760 bytes) |

Largest crates by `.text` (`cargo bloat --release --crates`): `cranelift_codegen` 3.6 MiB, `aw_engine` 2.5 MiB, `std` 1.5 MiB, `wasmtime` 1.3 MiB, `cranelift_assembler_x64` 1.3 MiB, `wasmparser` 1.1 MiB, `rustls` 514 KiB, `reqwest` 400 KiB. `wasmtime-wasi-http` itself is 61 KiB; the `hyper`, `h2` and `hyper-util` code it brings in (about 220 KiB) is now shared with the registry client, so it adds under 0.5% of `.text`.

## Documentation
- `README.md` (from the proposal, checked against the code, with install and quickstart), `docs/manifest.md`, new `docs/capabilities.md` and `docs/wit.md`, `docs/writing-hooks.md`, regenerated `docs/commands.md` and `docs/errors.md`, the `aw-manifests` skill.
