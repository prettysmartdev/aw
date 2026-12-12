# CI/CD

## Pull requests and main
- `make check` on Linux and macOS: lint (host, guest, WIT), unit, component and end-to-end tests.
- Guest components are built and their digests recorded as build artifacts.
- Budget: the PR gate finishes in under 10 minutes.

## Scheduled
- Nightly: live provider and registry tests (pulling the released components from ghcr.io), binary-size report, dependency audit.

## Release
- `make release VERSION=x.y.z` checks that the workspace and guest are at that version and the tree is clean, then tags the commit `vx.y.z` and pushes the tag; `.github/workflows/release.yml` then:
  1. builds every default component once and publishes those bytes to `ghcr.io/prettysmartdev/aw-<name>` as OCI artifacts (one `application/wasm` layer), tagged `x.y.z` and `x.y`,
  2. writes their digests and the `setup` presets of the default model components into the published-components table (`cargo xtask published`) that the binaries are built with, and opens a pull request committing it to `main`,
  3. builds the static `aw` binaries (and `awpkg`, planned, #9) for Linux (musl) and macOS on x86_64 and aarch64 with the `dist` profile; `aw-test` and its fake programs never ship,
  4. publishes `aw-x.y.z-<target>.tar.gz` archives with `SHA256SUMS` as a GitHub release and renders `packaging/homebrew/aw.rb.in` into the tap `prettysmartdev/homebrew-tap` (with the `HOMEBREW_TAP_TOKEN` secret),
  5. verifies the release as its last job: downloads an archive, checks its digest, sets up an agent in an empty aw home and pulls every component anonymously from ghcr.io.
- From decision to verified release in under an hour. Expensive checks that do not protect correctness or security run nightly instead of blocking the release.
