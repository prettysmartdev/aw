---
name: release-prep
description: Prepares an aw release on a release/vX.Y.Z branch, then walks the maintainer through running it. Sets the version, brings the README and docs up to date, writes the release notes and a blog post, runs the pre-release checks, then hands over the one release command, `make release`. Use when asked to "prepare release vX.Y.Z", "bump the version", "get ready to release" or "write the release notes". It never pushes, tags or runs `make release` itself.
---

# Release prep

A release of aw is two parts:

1. **Prep** (this skill): on a `release/vX.Y.Z` branch, set the version, update the docs, write `docs/releases/vX.Y.Z.md` and a blog post, run the checks, and commit. Push nothing.
2. **Release** (the maintainer): `make release VERSION=vX.Y.Z` from that branch. It publishes the components, squash-merges the branch through a pull request once CI passes, tags the squash commit on `main`, follows the release workflow until the release is published and verified, then has a workflow publish the SDK crates to crates.io, and resumes from where it stopped when run again. `aspec/devops/cicd.md` describes every step.

Do not push, open pull requests, tag or run `make release`. All of these are the release command's job, and they publish things that cannot be taken back.

## Step 1: Start the branch

Get the version from the request (such as `v0.2.0`); ask if it is not given. Then start from a clean, current `main`, or resume the branch if it already exists:

```bash
git fetch origin
git status --porcelain            # must be empty
git switch release/vX.Y.Z 2>/dev/null || git switch -c release/vX.Y.Z origin/main
```

If the branch exists but is behind `origin/main`, rebase it: `git rebase origin/main`.

## Step 2: Gather what changed

Run these together:

```bash
prev=$(git describe --tags --abbrev=0 2>/dev/null || true)   # empty for the first release
git log ${prev:+$prev..}HEAD --oneline --no-merges
git log ${prev:+$prev..}HEAD --merges --oneline              # older merge commits; main takes squash merges, each named "<title> (#n)"
grep -m1 '^version' Cargo.toml
gh pr list --state merged --base main --limit 50 --json number,title,closingIssuesReferences
```

Read the merged pull requests since the last release and the GitHub issues they close (`gh issue view <n>`). For each user-visible change, note what it lets a user do and which doc should mention it. Also read:

- `docs/releases/`: earlier notes, for their format (none before the first release).
- `docs/blog/`: earlier posts, for voice and length (none before the first).
- `README.md`, `docs/00-getting-started.md` and the numbered guide each change belongs in.

## Step 3: Set the version

```bash
scripts/set-version.sh X.Y.Z
```

It sets `[workspace.package] version` in `Cargo.toml` and `guest/Cargo.toml` (they must match: `aw new` scaffolds `aw-sdk` at the host's version), refreshes `Cargo.lock` and `guest/Cargo.lock`, and sets the published-components table (`crates/aw-data/src/published.rs`) to the version, with no digests. Never edit the table's digests by hand. `make release` publishes the components and commits the digests.

Pick the version with semver as it applies before 1.0: a minor bump (`0.2.0`) for new features or any breaking change to the CLI, the manifest format or the WIT contracts, and a patch bump (`0.1.1`) for fixes only. When the minor version changes, find docs and examples that name the old series:

```bash
git grep -nF "@0.1" -- README.md docs examples skills   # the old series
```

Update the ones that show what users should type. `aw init` writes `aw:<name>@<series>` from the table, so examples should match.

Then freeze the WIT contract this release ships, so host tests go on loading components built against it (`aspec/architecture/wit.md` rule 2). Skip it if `wit/` has not changed since the last release, which this shows by printing nothing:

```bash
git diff --stat "$prev" -- wit/aw-hooks wit/aw-host wit/aw-worlds
```

Otherwise:

```bash
mkdir -p wit/released/vX.Y.Z
cp -R wit/aw-hooks wit/aw-host wit/aw-worlds wit/released/vX.Y.Z/
```

- Add `wit/released/vX.Y.Z` to `RELEASED_WIT` in `crates/xtask/src/main.rs`.
- Add a small fixture in `guest/fixtures/` built against the copy, as `fixture-tools-v0-2` is, for a hook kind this version changed, and a host test that loads it, as in `crates/aw-engine/tests/progress.rs`.
- Name the release and the fixture in `wit.md` rule 2.
- Run `cargo xtask wit-check`.

If `wit/` changes on the branch after this, copy it again. A copy is never edited once its release is out.

## Step 4: Bring the docs up to date

The docs describe the current behaviour, so they are usually updated alongside the code. Check them; don't assume.

- **README.md**: new commands go in the Commands block, one line each. A major new capability may deserve a short section or a line in "Things you can build", but only if it is true today. Planned work is described as planned, with its issue.
- **docs/00-getting-started.md**: whatever a new user meets in a first session, such as a new first-run question or a changed install step.
- **The numbered guides** (`docs/01-concepts.md` to `docs/06-wit-interfaces.md`): every new command, flag, manifest field, grant, hook kind and WIT change is documented where it belongs. Follow each page's style: plain sentences, tables for fields and flags, and examples that run.
- **The generated references** (`docs/07-command-reference.md`, `docs/08-error-reference.md`): regenerate with `make docs`, never by hand.
- **docs/09-comparisons.md**: update it if this release changes a row, or if a comparison is plainly out of date.
- **skills/**: the hook-authoring skills follow `aw-sdk` and the WIT contracts (`AGENTS.md`). If either changed, update them.

## Step 5: Write the release notes

Create `docs/releases/vX.Y.Z.md`. `make release` refuses to run without it, or while it holds `TODO`, `TBD`, `FIXME` or `XXX`. It becomes the body of the GitHub release, after which `scripts/release-notes.sh` adds install steps and the pinned component digests, and GitHub adds the list of merged pull requests. Don't repeat any of that.

```markdown
# Release vX.Y.Z

One or two sentences on what this release is about.

## Features

- **Feature name**: what it lets you do and why it matters, in one or two sentences. Link the guide that covers it.

## Improvements

- **Improvement**: what changed for the user.

## Fixes

- Fixed <symptom> when <situation>.

## Breaking changes

- What breaks, who it affects and what to change. Leave the section out when there are none.
```

Keep it factual and short, in the docs' plain voice. No marketing language. Write about what a user of aw would notice, not about the internals. For the first release, replace the sections with a short overview of what aw is and what 0.1 can do, and point to Getting started.

Every link is a full, live URL, never an in-repository relative link such as `../03-manifests.md`. The notes become the body of the GitHub release, where relative links break. Link a guide at the release tag, the way `scripts/release-notes.sh` links Getting started: `https://github.com/prettysmartdev/aw/blob/vX.Y.Z/docs/03-manifests.md#reloading`. Pinning the tag keeps the link describing the release even after the docs change.

## Step 6: Write a blog post

Create `docs/blog/NNNN-slug.md`: the next four-digit number (`0001` for the first post), and a short lowercase, hyphenated slug that names the theme rather than the version (`a-loop-made-of-components`, not `v0-1-0`).

Style:

- First person, from the maintainer: "I wanted…", "I built…".
- Open with the problem or itch, not the feature. Explain why it matters before what it does.
- Write about what people can now do, the problems solved and what the sandbox protects, not about how the code works.
- Show it working with short shell or TOML blocks taken from the docs and examples, and checked against the current behaviour. Screenshots are placeholders for the maintainer, inside an HTML comment so no broken image is published: `<!-- screenshot: the approval prompt for a shell call -->`.
- Put the install in the first third.
- No buzzwords ("revolutionary", "seamless", "robust", "game-changing") and no throat-clearing ("In this post I will…", "I'm excited to announce…").
- 400 to 600 words.
- End with a pointer to the repository and that feedback, issues and contributions are welcome. Not a long call to action.
- Links are full, live URLs, never in-repository relative links: the post is published outside the repository. Link the release notes as the GitHub release (`https://github.com/prettysmartdev/aw/releases/tag/vX.Y.Z`) and guides at the release tag, as in the notes.

```markdown
# aw X.Y: Short title

<one or two sentences: the itch>

---

    curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
    export ANTHROPIC_API_KEY=...
    aw

---

<body: two to four short sections>

---

<one short paragraph: where to find aw, and that feedback is welcome>
https://github.com/prettysmartdev/aw
```

The first time `docs/releases/` or `docs/blog/` is created, add both to the "More" list in `docs/contents.md`.

## Step 7: Run the pre-release checks

Run them all and fix what they report, so that `make release` meets no surprise in CI:

```bash
make docs                                     # the generated references are current
make check                                    # lint and every offline test
cargo xtask sync                              # the table's presets match the components built
```

Also:

- Every relative link in `README.md` and `docs/` resolves, including the anchors.
- The release notes and the blog post have no relative links (`grep -nE "\]\((\.|[a-z0-9-]+\.md)" docs/releases/vX.Y.Z.md docs/blog/NNNN-slug.md` finds nothing), and every `blob/vX.Y.Z/docs/...` link names a file and heading anchor that exist on this branch.
- The blog post's and notes' examples match the current CLI: run the commands they show against a local build (`cargo run -p aw -- …` with a temporary `AW_HOME`).
- `aspec/` and the code still agree for everything this release touches (`AGENTS.md`).

If `make check` fails, fix the cause on this branch and commit it; don't work around a failing test. If a fix is too large for the release, stop and tell the maintainer.

## Step 8: Commit

Commit the prep on `release/vX.Y.Z`, as one commit or a few clear ones (the version, the docs, the notes and post):

```bash
git add -A
git commit -m "Prepare vX.Y.Z"
```

Then check what `make release` will check in its preflight that you can see from here: the working tree is clean, the branch contains `origin/main`, both manifests, both lock files and the table are at the version (`scripts/published-digests.sh | head -1`), and the notes have no placeholders. If `cargo-deny` is installed, run the dependency audit it runs, for both workspaces: `cargo deny --locked check advisories bans sources`, and in `guest/` with `--config ../deny.toml` after `--locked`. Its preflight also checks what only the maintainer's machine can: `gh` access, the release workflows on `main`, the install script, and that every `aw-*` package on ghcr.io is public. It stops before changing anything if any check fails.

## Checklist

- [ ] On `release/vX.Y.Z`, containing `origin/main`, with a clean working tree
- [ ] `scripts/set-version.sh X.Y.Z` run: both manifests, both lock files and the table at the version, with no digests
- [ ] `wit/released/vX.Y.Z` holds the WIT this release ships, with a fixture and a host test, or `wit/` is unchanged since the last release
- [ ] References to the old series updated where users copy them
- [ ] README, Getting started and the numbered guides cover every user-visible change; `make docs` run
- [ ] `docs/releases/vX.Y.Z.md` written, with no placeholders and only full URLs in its links
- [ ] `docs/blog/NNNN-slug.md` written, 400–600 words, with only full URLs in its links; `docs/contents.md` links both folders
- [ ] `make check` passes and links resolve
- [ ] Everything committed, and the local preflight checks of step 8 pass
- [ ] Nothing pushed, no pull request opened, nothing tagged, `make release` not run

## Hand-off: walking the maintainer through the release

Tell the maintainer what was prepared (version, notes, post, docs touched, anything you could not check), then give them the command and what to expect from it:

```bash
make release VERSION=vX.Y.Z
```

Run it from this checkout, on `release/vX.Y.Z`. It prints numbered steps with the time elapsed and follows each GitHub Actions run job by job. Expect about 30 to 45 minutes. If it stops, it prints why and what to do; after fixing, the same command resumes. The jobs that publish (the components, `promote`, `publish` and the crates) each wait for a reviewer of the `release` environment: when the command says a job waits for approval, approve it on the run's page (Review deployments). `make release-status VERSION=vX.Y.Z` shows where it is at any time.

Explain where it may stop:

1. **Preflight**: it checks everything first and lists every problem it finds, changing nothing until all pass. Typical first-time ones: `gh` needs the `read:packages` scope (`gh auth refresh -h github.com -s read:packages`), the release tooling is not merged to `main` yet, `jq` or `cargo-deny` is not installed (`make setup` installs `cargo-deny`), or the dependency audit reports a new advisory. Fix them, then run again. No crates.io token or `cargo login` is needed: a workflow publishes the crates. Before a first release with this setup, check with the maintainer that the one-time setup in `aspec/devops/cicd.md` is done: the `release` environment has required reviewers, and each SDK crate has its trusted publisher on crates.io.
2. **Publishing the components (step 3)**: once the workflow has published them, the command lists each component's digest and asks before it commits them to the branch: compare them with the SHA-256 column of the run's summary and press `y`. If a component is already on ghcr.io at this version with bytes the commit does not build, the workflow fails, and fails again on every re-run: a published version is never replaced, so release the next version. A re-run needs a byte-identical build, and there is no override.
3. **Components not public (step 4)**: expected on the first release, and whenever a release adds a component. ghcr.io creates new packages private. The command lists each package's settings page and waits. On each page: Danger Zone > Change visibility > Public, and under Manage Actions access, check that `prettysmartdev/aw` has the Write role. Then press `y`: it checks again, lists any still private, and carries on once all are public. (`q` stops; running the command again resumes there.)
4. **CI failure on the release pull request (step 6)**: for a flaky test, run again; it re-runs the failed checks. For a real failure, fix it on `release/vX.Y.Z`, commit, and run again.
5. **Merge refused (step 7)**: branch protection wants a review or another check. Satisfy it (or merge the pull request by hand), then run again.
6. **Release workflow failure (step 9)**: for a transient failure (a runner, the network), run again to re-run the failed jobs. If the tagged source is wrong, the tag cannot move: fix it on `main` and release the next patch version, starting this skill again.
7. **Crate publishing failure (step 11)**: the release itself is already out. The `publish-crates` workflow publishes the crates with crates.io trusted publishing. For a network error, run again: it re-runs the job, and crates already published are skipped. If crates.io refuses the workflow, a crate's trusted publisher is missing or names another workflow or environment (`aspec/devops/cicd.md`, one-time setup).

When it prints "aw X.Y.Z is released", the release is verified: the GitHub release is public with all four archives, each with a build-provenance attestation, and `SHA256SUMS`, it is the latest release (so `curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh` installs it, which the release workflow also ran on Ubuntu, macOS and Alpine), every component's series tag is the released one, and every `aw-*` package on ghcr.io is public; then `aw-sdk-macros`, `aw-sdk` and the two provider crates are on crates.io at the version. Homebrew is not part of it: the tap repository picks up new releases on its own. Suggest publishing the blog post wherever the maintainer posts, and deleting the merged release branch.

Remind them of what the release does not undo: published component and crate versions are never replaced, and a tag never moves. A mistake in a release is fixed by the next one.
