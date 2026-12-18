# CI/CD

## Pull requests and main
- Every test runs on Linux and on macOS for every pull request; `make check` runs the same checks locally, in one go.
- Guest components are built and their digests recorded as build artifacts.
- Budget: the PR gate finishes in under 5 minutes on Linux and under 10 on macOS. The job timeouts are safety limits with room for a cold build, not the budget.

### Jobs
The `ci` workflow runs these jobs, in parallel where it can:

| Job | Runs on | What it does |
|---|---|---|
| `lint` | Linux | `make lint`: formatting, Clippy (host and guest), WIT, layers and skills checks, host doctests and the guest's native tests |
| `build (os)` | Linux, macOS | builds the guest components, checks `cargo xtask sync`, builds the host tests into a nextest archive (`make test-archive`) and uploads the archive, the components and their digests. It also counts the tests of the whole workspace, independently of the archive. On macOS it also runs the doctests and guest native tests that Linux runs in `lint`, so every test runs on both |
| `test (os, k/N)` | Linux (3 shards), macOS (4 shards) | downloads the archive and runs one hash partition of it with `make test-shard SHARD=k/N`, counting the tests that passed |
| `ci` | Linux | the one required check: fails unless every job above succeeded and each OS's shards together passed exactly the number of tests its build counted, so a lost or empty shard cannot pass |

Each OS starts its shards when its own build finishes, so Linux never waits for macOS. Shards extract the archive at the same checkout path as the build, because test binaries carry compile-time paths. **`ci` is the check to watch and to require** in branch protection; the other jobs only feed it, and their names may change with the layout.

The count is of every test in the workspace, so a test marked `#[ignore]` fails `ci`: no test is skipped on a pull request. The workflow's token is read-only (`contents: read`). The archive, components and counts handed from job to job are kept for one day; after that, re-run all jobs rather than one.

### Caching
Lint and build jobs restore a Rust cache (`Swatinem/rust-cache`) for the host and guest workspaces. Only runs on `main` save it, so pull requests read the cache and never write it. Shards have no Rust cache. A change to `Cargo.lock` misses the cache and rebuilds dependencies, which are optimised in test builds (`testing.md`), so that run is slower.

### Dependency updates and review
- Dependabot (`.github/dependabot.yml`) opens weekly pull requests for both Cargo workspaces and for the actions the workflows use; they pass `ci` like any change.
- `.github/CODEOWNERS` names the owner as reviewer of `.github/`, `scripts/`, `aspec/` and the published-components table (`crates/aw-data/src/published.rs`).
- `SECURITY.md` says how to report a vulnerability: privately, as a GitHub security advisory on the repository.

## Scheduled
- Nightly: Clippy (host and guest) on macOS, live provider and registry tests (pulling the released components from ghcr.io), binary-size report, dependency audit.

### Dependency audit
`cargo deny --locked check advisories bans sources`, with `deny.toml`, on both workspaces' lock files: it fails on a known vulnerability, a yanked crate, an unmaintained direct dependency, a git dependency or a registry other than crates.io. An advisory is accepted only by an entry in `deny.toml` with its reason. The same command runs nightly, in the preflight of `make release` and in the release workflow's `verify` job, so a release is never the first to see it fail.

## Release
A release is prepared, then run with one command.

- **Prepare** with the release-prep skill (`.agents/skills/release-prep`): on a `release/vX.Y.Z` branch it sets the version, checks the docs, writes `docs/releases/vX.Y.Z.md` and a blog post, and runs the pre-release checks. It commits, and pushes nothing.
- **Release** with `make release VERSION=vX.Y.Z`, run by the maintainer from that branch. It prints each step as it goes, follows the GitHub Actions runs job by job, and returns only when the release is published and verified and the SDK crates are on crates.io. It keeps no state of its own: each step checks GitHub, git, ghcr.io and crates.io to see whether it is done, so after any failure the same command, from any clone, resumes where it stopped.
- `make release-status VERSION=vX.Y.Z` reports how far a release has got, and changes nothing.

### Steps of `make release`
1. **Preflight.** `git`, `gh`, `curl` and `jq` are installed, `gh` is logged in with write access and the `read:packages` scope, the release workflows are on `main`, the install script is live at `https://prettysmart.dev/install/aw.sh`, and every `aw-*` package on ghcr.io is public. For the SDK crates not yet on crates.io at the version, `cargo` is installed, crates.io still accepts the token `cargo login` saved (one kept in a credential provider cannot be read, so it is left to step 11), and, when the token can say whose it is, that its account owns each of them that exists (a token with scopes, such as `publish-update`, cannot, so ownership is then left to `cargo publish`). The checkout is on a clean `release/vX.Y.Z` that contains `origin/main`, with `Cargo.toml`, `guest/Cargo.toml` (its version, and the exact versions the published crates require of each other), both lock files and the published-components table at the version, and `docs/releases/vX.Y.Z.md` written without placeholders. The dependency audit passes on both lock files (`cargo-deny`, which `make setup` installs). Preflight runs every check and lists every problem; nothing is changed until all pass.
2. **Push** `release/vX.Y.Z`.
3. **Publish the components.** Dispatches `.github/workflows/release-components.yml` on the branch. It runs only on the branch `release/vX.Y.Z` (a tag of that name is refused). It builds every component in `guest/components/` with `--locked`, publishes each to `ghcr.io/prettysmartdev/aw-<name>:x.y.z` as an OCI artifact with one `application/wasm` layer, and writes the published-components table (`cargo xtask published`) from the published bytes. A component version is published once: one already on ghcr.io is never replaced, and is reused only when its bytes are the ones the commit builds, so a re-run gives the same table. One with other bytes fails the run, which then writes no table: a release never pins bytes its source does not build, so release a new version. `make release` takes a table only from a run that succeeded, and from it only each component's name and digest: it writes those digests into the branch's own table, checks that nothing else in the file changes, lists them, and asks before it commits and pushes (without a terminal it stops instead). No line of the run's file is committed, since the table is compiled into aw. The tagged source so pins exactly the bytes its binaries load.
4. **Check that every package is public.** Every `aw-*` package under the organisation on ghcr.io must be public, read from the GitHub packages API: those of this release's components, of earlier ones, and of components no longer in the tree. Visibility is per package, so this covers every published tag. Each pinned component must also pull anonymously at its digest. New ghcr.io packages start private: on a first release, and whenever a release adds a component, this step lists the packages with their settings pages and waits: make them public, press `y`, and it checks again, for as long as it takes (`q` stops the release). A pinned component that is public but cannot be pulled yet is waited for the same way. Preflight (step 1) and the final check (step 10) check visibility with the same loop. Without a terminal to answer at, the release stops with the list instead.
5. **Open the release pull request** from the branch to `main`, with the release notes as its body.
6. **Wait for CI** (the `ci` check, which covers every test on Linux and macOS) on the release commit. A failure stops the release. Run the command again to re-run checks that failed, or push a fix to the branch first.
7. **Merge** the pull request with a merge commit, only at the commit CI passed. A required review or other branch protection stops the release until it is satisfied.
8. **Tag** the merge commit `vX.Y.Z` (annotated) and push the tag.
9. **Follow `.github/workflows/release.yml`**, which the tag starts. It builds only from the tagged source:
   1. `verify`: the versions, the notes, that the tagged commit is on `main` (a tag on any other commit fails here, before anything is built), the dependency audit, and that every pinned component is public at its digest.
   2. `binaries`: static `aw` for Linux (musl) and macOS on x86_64 and aarch64 with the `dist` profile (and `awpkg`, planned, #9). `aw-test` and its fake programs never ship.
   3. `promote`: tags every component `x.y`, which `aw init` writes as `aw:<name>@x.y`. Tags on ghcr.io can move, so it resolves each `x.y.z` to its manifest digest, checks that manifest's one wasm layer against the table, and puts `x.y` on the digest, not on the tag.
   4. `smoke`: on Linux x86_64 and aarch64 and macOS aarch64, checks an archive, sets up an agent in an empty aw home and pulls every component anonymously.
   5. `publish`: checks once more that every component's `x.y` tag is the pinned digest, then the GitHub release `aw x.y.z` with the `aw-x.y.z-<target>.tar.gz` archives, `SHA256SUMS`, and notes from `scripts/release-notes.sh`: the release notes, how to install, the pinned digests, then the merged pull requests GitHub lists. A re-run never replaces the archives of a published release.
   6. `install`: installs with `curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh`, as the docs say, and checks the version: on Ubuntu x86_64 and aarch64 (dash), macOS (bash as `sh`) and Alpine (busybox `ash`, with `wget` for want of `curl`).
   7. `verify-published`: downloads every archive as anyone would and checks `SHA256SUMS`, and both tags of every component.

   A failed job stops the release; running the command again re-runs the failed jobs. The tag never moves: a problem in the tagged source is fixed on `main` and released as the next patch version.
10. **Verify the published release** from the maintainer's machine: the release is public with every archive and is GitHub's latest (which the install script installs), every component's `x.y` tag is the released one, and every `aw-*` package is public.
11. **Publish the SDK crates to crates.io**: `aw-sdk-macros`, `aw-sdk`, `aw-provider-anthropic` and `aw-provider-openai`, in that order, with `cargo publish` from a clean worktree at the tag, using the maintainer's `cargo login`. Only after step 10, so crates.io never has a version of these crates that aw has not released: `aw new` scaffolds `aw-sdk` at the binary's own version. Each requires the ones before it at exactly the release's version. A crate already on crates.io at the version is skipped, so a re-run publishes only what is missing. A crate version is published once; a mistake in one is fixed by the next release.

Homebrew is not part of the release: the tap repository `prettysmartdev/homebrew-tap` picks up new releases with its own automation.

Nothing becomes public before the smoke tests pass except the components (step 3) and their `x.y` tags (step 9.3). The crates are published last, once the release is verified (step 11). From decision to verified release in under an hour. Expensive checks that do not protect correctness or security run nightly instead of blocking the release.

### One-time setup
- **Workflow permissions.** Each release job asks for only what it needs (`packages: write` to publish components, `contents: write` to publish the release). The repository default can stay read-only.
- **Repository rules.** These are settings, not files, and the workflows' own checks (the tag is on `main`, components come from the release branch) do not replace them: protect `main` (pull requests only, the `ci` check required, review from code owners), add a tag ruleset for `v*` so only maintainers create release tags and none is moved or deleted, and turn on private vulnerability reporting, which `SECURITY.md` points to. With a required review, step 7 waits for it.
- **Install script.** `https://prettysmart.dev/install/aw.sh`, served outside this repository and written for POSIX `sh`, installs the latest release. It finds the archive by its target triple (`aw-<version>-<triple>.tar.gz`) and installs it only if it matches its line in the release's `SHA256SUMS` (`<sha256>  <file>`, as `shasum -a 256` writes it). Neither the archive names nor that file may change without the script.
- **ghcr.io.** The organisation allows public packages (Settings > Packages). The first publish of each component creates its package, private, and links it to this repository through the `org.opencontainers.image.source` annotation. Make each package public, and check that this repository has the Write role under its Manage Actions access. `make release` lists the links and waits while one is not public.
- **crates.io.** The SDK crates are published from the maintainer's crates.io account. The first release creates them; any other maintainer who releases must be added as an owner of each (`cargo owner --add <login> <crate>`).
- **Maintainer.** `gh` logged in with write access to this repository and the `read:packages` scope (`gh auth refresh -h github.com -s read:packages`), `git` able to push branches and tags to it, `jq` and `cargo-deny` installed (`make setup`), and `cargo login` with a crates.io token that has the `publish-new` and `publish-update` scopes. The preflight of `make release` checks all of the above that it can see.
