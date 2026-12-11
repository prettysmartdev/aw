# CI/CD

## Pull requests and main
- `make check` on Linux and macOS: lint (host, guest, WIT), unit, component and end-to-end tests.
- Guest components are built and their digests recorded as build artifacts.
- Budget: the PR gate finishes in under 10 minutes.

## Scheduled
- Nightly: live provider and registry tests, binary-size report, dependency audit.

## Release
- `make release VERSION=x.y.z` tags the commit; CI then:
  1. builds the static `aw` (and `awpkg`) binaries for Linux and macOS on x86_64 and aarch64,
  2. builds and publishes every default component to `ghcr.io/prettysmartdev/aw-*` as OCI artifacts,
  3. writes the published digests into the release's built-in defaults table,
  4. publishes binaries with checksums, and verifies them by downloading and running a smoke test with the published components.
- From decision to verified release in under an hour. Expensive checks that do not protect correctness or security run nightly instead of blocking the release.
