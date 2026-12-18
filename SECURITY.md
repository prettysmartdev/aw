# Security

## Reporting a vulnerability

Report it privately, not in a public issue or pull request: open the repository's [Security tab](https://github.com/prettysmartdev/aw/security) and choose **Report a vulnerability**, which opens a private security advisory that only the maintainers can see.

Say what you found, the version of aw (`aw --version`), and how to reproduce it: a manifest and the steps are best. The maintainers answer in the advisory, and coordinate the fix and its release with you there.

## What counts

aw's security rules are in [`aspec/architecture/security.md`](aspec/architecture/security.md), and [Capabilities and limits](docs/04-capabilities-and-limits.md) explains them for users. A way for a component to do what its manifest does not grant, to read a secret it was not given, or for aw to load component bytes other than the ones a manifest or a release pins, is a vulnerability. So is a problem in how aw is built and released: the workflows in `.github/`, the scripts in `scripts/`, and the components published to `ghcr.io/prettysmartdev`.

## Verifying a release

Every release archive and every published component file of a release after 0.1.0 has a GitHub build-provenance attestation, made by the release workflows. To check that a download was built by this repository:

```sh
gh attestation verify <file> --repo prettysmartdev/aw
```

## Supported versions

Fixes go into the latest release. A published release, component version or crate version is never replaced: a fix is always a new version.
