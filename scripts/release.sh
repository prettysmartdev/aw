#!/usr/bin/env bash
# Releases aw (aspec/devops/cicd.md):
#
#   scripts/release.sh run    X.Y.Z   # make release VERSION=vX.Y.Z
#   scripts/release.sh status X.Y.Z   # make release-status VERSION=vX.Y.Z: reports only
#
# `run` starts from the release/vX.Y.Z branch the release-prep skill
# committed, and ends when the release is published and verified and, after
# that, the SDK crates are on crates.io. Its preflight checks everything it
# can, and changes nothing until all of it passes. It keeps no state of its
# own: each step checks GitHub, git, ghcr.io and crates.io to see whether it
# is done, so running it again resumes where it stopped, from any clone.
# Written for bash 3.2, as macOS ships it.
set -euo pipefail

usage() {
  echo "usage: make release VERSION=vX.Y.Z  (or make release-status VERSION=vX.Y.Z)" >&2
  exit 2
}

[ $# -eq 2 ] || usage
MODE=$1
VERSION=${2#v}
[ -n "$VERSION" ] || usage
case $MODE in run | status) ;; *) usage ;; esac
if ! [[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "\`$2\` is not a version: use vX.Y.Z, as in v0.1.0" >&2
  exit 2
fi

TAG=v$VERSION
SERIES=${VERSION%.*}
BRANCH=release/$TAG
REPO=${AW_RELEASE_REPO:-prettysmartdev/aw}
INSTALLER=https://prettysmart.dev/install/aw.sh
OWNER=${REPO%%/*}
TABLE=crates/aw-data/src/published.rs
NOTES=docs/releases/$TAG.md
REQUIRED_CHECKS="ci"
TARGETS="aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl"
CRATES="aw-sdk-macros aw-sdk aw-provider-anthropic aw-provider-openai"
CRATES_IO=https://crates.io
# crates.io asks API clients to name themselves.
CRATES_UA="aw-release (https://github.com/$REPO)"
POLL=${AW_RELEASE_POLL:-15}
ROOT=$(git rev-parse --show-toplevel)
cd "$ROOT"
START=$(date +%s)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"; git worktree prune 2> /dev/null || true' EXIT

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  BOLD=$'\033[1m' DIM=$'\033[2m' RED=$'\033[31m' GREEN=$'\033[32m' YELLOW=$'\033[33m' RESET=$'\033[0m'
else
  BOLD='' DIM='' RED='' GREEN='' YELLOW='' RESET=''
fi
TAB=$'\t'
STEP=0
STEPS=11
STEP_TITLE=""
PROBLEMS=0
# Set during preflight: a failed check is reported, the checks go on, and
# preflight stops once at the end with every problem it found.
COLLECT=0

clock() {
  local s=$(($(date +%s) - START))
  printf '%s[%02d:%02d]%s' "$DIM" $((s / 60)) $((s % 60)) "$RESET"
}
step() {
  STEP=$((STEP + 1))
  STEP_TITLE=$*
  printf '\n%s %s[%d/%d] %s%s\n' "$(clock)" "$BOLD" "$STEP" "$STEPS" "$*" "$RESET"
}
say() { printf '%s   %s\n' "$(clock)" "$*"; }
ok() { printf '%s   %s✓%s %s\n' "$(clock)" "$GREEN" "$RESET" "$*"; }
warn() { printf '%s   %s!%s %s\n' "$(clock)" "$YELLOW" "$RESET" "$*"; }
bad() {
  printf '%s   %s✗%s %s\n' "$(clock)" "$RED" "$RESET" "$*" >&2
  PROBLEMS=$((PROBLEMS + 1))
}
# Stops the release with what to do; running it again resumes.
stop() {
  bad "$1"
  shift
  local line
  for line in "$@"; do printf '       %s\n' "$line" >&2; done
  if [ "$MODE" = run ]; then
    printf '\n%sThe release stopped at step %d/%d (%s).%s\n' "$BOLD" "$STEP" "$STEPS" "$STEP_TITLE" "$RESET" >&2
    printf 'Fix the above and run `make release VERSION=%s` again: it resumes here.\n' "$TAG" >&2
  fi
  exit 1
}
# A failed check: stops the release, or during preflight is collected.
check_failed() {
  if [ "$COLLECT" = 1 ]; then
    bad "$1"
    shift
    local line
    for line in "$@"; do printf '       %s\n' "$line" >&2; done
  else
    stop "$@"
  fi
}

# --- facts -----------------------------------------------------------------

# The commit tag $TAG names on origin, annotated or not.
remote_tag_commit() {
  local refs
  refs=$(git ls-remote origin "refs/tags/$TAG" "refs/tags/$TAG^{}")
  echo "$refs" | awk -v peeled="refs/tags/$TAG^{}" -v plain="refs/tags/$TAG" '$2 == peeled { p = $1 } $2 == plain { t = $1 } END { print (p != "" ? p : t) }'
}
remote_branch_commit() { git ls-remote origin "refs/heads/$BRANCH" | cut -f1; }

# number, state, url, head commit and merge commit of the release PR.
pr_fields() {
  gh pr list -R "$REPO" --head "$BRANCH" --state all --limit 1 \
    --json number,state,url,headRefOid,mergeCommit \
    --jq '.[0] // empty | [.number, .state, .url, .headRefOid, (.mergeCommit.oid // "")] | @tsv'
}

# Whether table file $1 pins every component at VERSION.
table_complete() {
  local lines
  lines=$(scripts/published-digests.sh "$1") || return 1
  [ "$(echo "$lines" | head -n 1)" = "$VERSION" ] || return 1
  ! echo "$lines" | tail -n +2 | grep -q ' -$'
}

# Writes to $2 the committed table with the digests of the run's table $1,
# and to $3 its `<name> <digest>` lines. The table is compiled into aw, so
# no line of the run's file is copied: only those pairs are read from it,
# each a component name and 64 hex digits (scripts/published-digests.sh).
pin_digests() {
  local artifact=$1 pinned=$2 pairs=$3
  table_complete "$artifact" ||
    stop "the table release-components wrote does not pin every component at $VERSION"
  scripts/published-digests.sh "$artifact" | tail -n +2 > "$pairs"
  if [ "$(cut -d' ' -f1 "$pairs")" != "$(scripts/published-digests.sh "$TABLE" | tail -n +2 | cut -d' ' -f1)" ]; then
    stop "release-components published other components than $TABLE lists" \
      "run cargo xtask sync --write on $BRANCH, commit, and run this again"
  fi
  awk -v pairs="$pairs" '
    BEGIN { while ((getline line < pairs) > 0) { split(line, pair, " "); digest[pair[1]] = pair[2] } }
    /^    \("[a-z0-9-]+", (None|Some\("[0-9a-f]+"\)), / {
      name = $0; sub(/^    \("/, "", name); sub(/".*/, "", name)
      rest = $0; sub(/^    \("[a-z0-9-]+", (None|Some\("[0-9a-f]+"\))/, "", rest)
      if (name in digest) $0 = "    (\"" name "\", Some(\"" digest[name] "\")" rest
    }
    { print }' "$TABLE" > "$pinned"
  # The result says what the run said, and differs from the committed
  # table in its digests only.
  [ "$(scripts/published-digests.sh "$pinned")" = "$VERSION"$'\n'"$(cat "$pairs")" ] ||
    stop "could not write the published digests into $TABLE" "its lines are not as cargo xtask published writes them"
  cmp -s <(without_digests "$TABLE") <(without_digests "$pinned") ||
    stop "could not write the published digests into $TABLE without changing anything else"
  if ! cmp -s "$artifact" "$pinned"; then
    warn "the run's table differs from $TABLE in more than digests; only its digests are used"
    say "  if $TABLE's presets or settings are stale, CI's cargo xtask sync check fails on the release commit"
  fi
}

# Table file $1 with every digest blanked.
without_digests() {
  sed -e 's/^\(    ("[a-z0-9-]*", \)None,/\1_,/' -e 's/^\(    ("[a-z0-9-]*", \)Some("[0-9a-f]*"),/\1_,/' "$1"
}

# Shows the digests in $1 that `make release` is about to commit to $TABLE,
# and asks. Returns once the maintainer agrees.
confirm_digests() {
  local pairs=$1 name digest answer
  say "$TABLE changes in these digests only:"
  while read -r name digest; do
    say "  aw-$name  $digest"
  done < "$pairs"
  say "they are the SHA-256 column of the run's summary, and what ghcr.io must serve (checked next)"
  interactive || stop "no terminal to confirm the digests at" "run this again at a terminal"
  while :; do
    printf '%s   %sCommit these digests to %s and push? y, or q to stop:%s ' "$(clock)" "$BOLD" "$BRANCH" "$RESET"
    read -r answer < /dev/tty || answer=q
    case $answer in
      y | Y | yes) return 0 ;;
      q | Q | n | N | no) stop "stopped before committing the published digests" "nothing was committed" ;;
    esac
  done
}

# The newest run of workflow $1 for event $2 on ref $3 at commit $4:
# id, status and conclusion.
find_run() {
  gh api "repos/$REPO/actions/workflows/$1/runs?event=$2&branch=$3&per_page=30" \
    --jq ".workflow_runs[] | select(.head_sha == \"$4\") | [.id, .status, (.conclusion // \"\")] | @tsv" |
    head -n 1
}

run_state() { gh api "repos/$REPO/actions/runs/$1" --jq '[.status, (.conclusion // "")] | @tsv'; }

# Follows run $1, printing each job as it starts and ends, until it ends.
# Succeeds when the run succeeded.
watch_run() {
  local id=$1 label=$2 prev="$TMP/jobs.prev" cur="$TMP/jobs.cur" state="" errors=0
  local name status conclusion
  printf '\t\t\n' > "$prev"
  say "$label: https://github.com/$REPO/actions/runs/$id"
  while :; do
    if gh api "repos/$REPO/actions/runs/$id/jobs?per_page=100" \
      --jq '.jobs[] | [.name, .status, (.conclusion // "")] | @tsv' > "$cur" 2> /dev/null; then
      while IFS=$TAB read -r name status conclusion; do
        case "$status/$conclusion" in
          queued/* | waiting/* | pending/*) say "${DIM}queued${RESET}  $name" ;;
          in_progress/*) say "running $name" ;;
          completed/success) ok "$name" ;;
          completed/skipped) say "${DIM}skipped $name${RESET}" ;;
          completed/*) bad "$name ($conclusion)" ;;
        esac
      done < <(grep -Fxv -f "$prev" "$cur" || true)
      mv "$cur" "$prev"
    fi
    if state=$(run_state "$id" 2> "$TMP/api.err"); then
      errors=0
    else
      errors=$((errors + 1))
      if [ "$errors" -ge 20 ]; then
        stop "GitHub has not answered about run $id for $errors tries: $(cat "$TMP/api.err")" \
          "the run goes on without this; run this again to follow it"
      fi
    fi
    case $state in completed*) break ;; esac
    sleep "$POLL"
  done
  conclusion=$(echo "$state" | cut -f2)
  if [ "$conclusion" = success ]; then
    return 0
  fi
  say "the run ended: $conclusion. The failed steps' logs end with:"
  gh run view "$id" -R "$REPO" --log-failed 2> /dev/null | tail -n 40 | sed 's/^/       /' >&2 || true
  return 1
}

# Re-runs the failed jobs of run $1 and waits until it is running again.
rerun_failed() {
  say "re-running the failed jobs of run $1"
  gh run rerun "$1" -R "$REPO" --failed > /dev/null
  local i
  for i in 1 2 3 4 5 6 7 8 9 10 11 12; do
    case $(run_state "$1") in completed*) sleep 5 ;; *) return 0 ;; esac
  done
}

# Waits up to two minutes for a run of workflow $1 to appear.
await_run() {
  local run="" i
  for i in $(seq 1 24); do
    run=$(find_run "$1" "$2" "$3" "$4")
    [ -n "$run" ] && break
    sleep 5
  done
  echo "$run"
}

# --- preflight checks ---------------------------------------------------------

# Fails when gh cannot be used, so the checks that need it are skipped.
check_tools() {
  local tool missing=0
  for tool in git gh curl jq shasum seq; do
    if ! command -v "$tool" > /dev/null; then
      check_failed "$tool is not installed"
      missing=1
    fi
  done
  [ "$missing" -eq 0 ] || return 1
  if ! gh auth status -h github.com > /dev/null 2>&1; then
    check_failed "gh is not logged in to github.com" "run: gh auth login -s read:packages"
    return 1
  fi
  local permission
  permission=$(gh repo view "$REPO" --json viewerPermission --jq .viewerPermission 2> /dev/null || echo NONE)
  case $permission in
    ADMIN | MAINTAIN | WRITE) ok "git, gh, curl and jq are ready; you can write to $REPO ($permission)" ;;
    *)
      check_failed "your GitHub account cannot write to $REPO ($permission)"
      return 1
      ;;
  esac
}

check_github_setup() {
  if gh api "repos/$REPO/contents/.github/workflows/release-components.yml" > /dev/null 2>&1; then
    ok "the release workflows are on $REPO's default branch"
  else
    check_failed "the release-components workflow is not on $REPO's default branch, so it cannot be dispatched" \
      "merge the release tooling into main first"
  fi
  if curl -fsSIL --retry 2 -o /dev/null "$INSTALLER"; then
    ok "the install script is live at $INSTALLER"
  else
    check_failed "the install script is not live at $INSTALLER" \
      "the docs and release notes tell users to install with it"
  fi
}

# --- ghcr.io ------------------------------------------------------------------
#
# Every package named aw-* under $OWNER must be public: the components of
# this release, of earlier ones, and any no longer in guest/components.
# Visibility is per package, so a public package has every tag public.

# Writes `<name> <visibility>` for each aw-* package of $OWNER to $1.
list_packages() {
  local base=orgs
  if [ "$(gh api "users/$OWNER" --jq .type 2> /dev/null)" = User ]; then base=users; fi
  PACKAGES_PAGE="https://github.com/$base/$OWNER/packages/container"
  gh api --paginate "$base/$OWNER/packages?package_type=container&per_page=100" \
    --jq '.[] | select(.name | startswith("aw-")) | [.name, .visibility] | @tsv' > "$1" 2> "$TMP/packages.err"
}
PACKAGES_PAGE="https://github.com/orgs/$OWNER/packages/container"

# Whether someone is at the terminal to answer.
interactive() { [ -t 0 ] && [ -t 1 ]; }

# How to make packages $@ public, one line each.
public_steps() {
  printf '%s\n' "ghcr.io creates new packages private. Open each package's settings page, then:" \
    "  1. Danger Zone > Change visibility > Public" \
    "  2. Manage Actions access: check that $REPO has the Write role"
  local name
  for name in "$@"; do printf '  %s\n' "$PACKAGES_PAGE/$name/settings"; done
}

# Checks that every aw-* package is public; returns the private ones in
# PRIVATE. Fails when the packages cannot be listed.
check_package_visibility() {
  PRIVATE=""
  if ! list_packages "$TMP/packages"; then
    if grep -qi 'read:packages\|scope' "$TMP/packages.err"; then
      check_failed "gh cannot list $OWNER's packages: its token lacks the read:packages scope" \
        "run: gh auth refresh -h github.com -s read:packages"
    else
      check_failed "cannot list $OWNER's packages on ghcr.io: $(head -n 3 "$TMP/packages.err")"
    fi
    return 1
  fi
  PRIVATE=$(awk -F'\t' '$2 != "public" { printf " %s", $1 }' "$TMP/packages")
  PACKAGE_COUNT=$(grep -c . "$TMP/packages" || true)
}

# Finds what is not public yet: PRIVATE, from the packages API, and with
# table file $1, UNPULLABLE: pinned components that are public but cannot
# be pulled anonymously yet. A pinned component published with other bytes
# stops the release. Fails when the packages cannot be listed.
find_unpublic() {
  UNPULLABLE=""
  check_package_visibility || return 1
  [ -n "${1:-}" ] || return 0
  local name digest public
  while read -r name digest; do
    case " $PRIVATE " in *" aw-$name "*) continue ;; esac
    if public=$(scripts/ghcr-digest.sh "$OWNER/aw-$name" "$VERSION"); then
      if [ "$public" != "$digest" ]; then
        stop "ghcr.io/$OWNER/aw-$name:$VERSION is $public, but the table pins $digest" \
          "a published version must not change: release a new version"
      fi
    else
      UNPULLABLE="$UNPULLABLE aw-$name"
    fi
  done < <(scripts/published-digests.sh "$1" | tail -n +2)
}

# Returns once every aw-* package is public and, with table file $1, every
# pinned component pulls anonymously at its digest. At a terminal it lists
# what to fix and checks again each time you press y, for as long as it
# takes. Without one it stops, or during preflight reports, with the list.
wait_until_public() {
  local table=${1:-} answer line lines
  find_unpublic "$table" || return 1
  while [ -n "$PRIVATE$UNPULLABLE" ]; do
    if ! interactive; then
      if [ -n "$PRIVATE" ]; then
        lines=("not public:$PRIVATE" "")
        # shellcheck disable=SC2086
        while IFS= read -r line; do lines+=("$line"); done < <(public_steps $PRIVATE)
        check_failed "some of aw's packages on ghcr.io are not public" "${lines[@]}"
      else
        check_failed "these components are public but cannot be pulled anonymously at $VERSION:$UNPULLABLE" \
          "check that release-components published them, then run this again"
      fi
      return 1
    fi
    if [ -n "$PRIVATE" ]; then
      warn "not public on ghcr.io:$PRIVATE"
      # shellcheck disable=SC2086
      public_steps $PRIVATE | sed 's/^/       /'
    fi
    if [ -n "$UNPULLABLE" ]; then
      warn "public, but not pullable anonymously at $VERSION yet:$UNPULLABLE"
      say "  a change can take a minute to reach ghcr.io; if it lasts, check that release-components published them"
    fi
    while :; do
      printf '%s   %sPress y when they are fixed to check again, or q to stop:%s ' "$(clock)" "$BOLD" "$RESET"
      read -r answer < /dev/tty || answer=q
      case $answer in
        y | Y | yes) break ;;
        q | Q | n | N | no) stop "stopped while waiting for aw's packages to be public" ;;
      esac
    done
    say "checking again"
    find_unpublic "$table" || return 1
  done
}

check_registry() {
  wait_until_public || return 0
  if [ "$PACKAGE_COUNT" -eq 0 ]; then
    ok "no aw-* packages on ghcr.io/$OWNER yet: the release creates them, then waits for you to make them public"
  else
    ok "all $PACKAGE_COUNT aw-* packages on ghcr.io/$OWNER are public"
  fi
}

# Checks every aw-* package is public, and that anyone can pull each
# component table file $1 pins, at its digest.
check_public_components() {
  wait_until_public "$1"
  ok "all $PACKAGE_COUNT aw-* packages on ghcr.io/$OWNER are public, and every pinned component pulls anonymously at its digest"
}

check_release_branch() {
  local branch
  branch=$(git symbolic-ref --quiet --short HEAD || echo "(detached)")
  if [ "$branch" != "$BRANCH" ]; then
    if git rev-parse --verify --quiet "refs/heads/$BRANCH" > /dev/null; then
      check_failed "you are on $branch, not $BRANCH" "run: git switch $BRANCH"
    else
      check_failed "there is no $BRANCH branch" "prepare the release first with the release-prep skill (.agents/skills/release-prep)"
    fi
    return
  fi
  if [ -n "$(git status --porcelain)" ]; then
    check_failed "the working tree has changes" "commit them to $BRANCH, or stash them"
  else
    ok "on $BRANCH with a clean working tree"
  fi
  git fetch --quiet origin main
  if git merge-base --is-ancestor origin/main HEAD; then
    ok "$BRANCH contains origin/main"
  else
    check_failed "$BRANCH does not contain origin/main" "run: git rebase origin/main"
  fi
  local manifest found versions_ok=1
  for manifest in Cargo.toml guest/Cargo.toml; do
    found=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$manifest")
    if [ "$found" != "$VERSION" ]; then
      versions_ok=0
      check_failed "$manifest is at $found, not $VERSION" "run: scripts/set-version.sh $VERSION"
    fi
  done
  if ! grep -A1 '^name = "aw-data"$' Cargo.lock | grep -q "^version = \"$VERSION\"$"; then
    versions_ok=0
    check_failed "Cargo.lock is not at $VERSION" "run: scripts/set-version.sh $VERSION"
  fi
  if ! grep -A1 '^name = "aw-sdk"$' guest/Cargo.lock | grep -q "^version = \"$VERSION\"$"; then
    versions_ok=0
    check_failed "guest/Cargo.lock is not at $VERSION" "run: scripts/set-version.sh $VERSION"
  fi
  local crate
  for crate in aw-sdk aw-sdk-macros; do
    if ! grep -q "^$crate = { path = \"[^\"]*\", version = \"=$VERSION\" }$" guest/Cargo.toml; then
      versions_ok=0
      check_failed "guest/Cargo.toml does not require $crate at exactly $VERSION" "run: scripts/set-version.sh $VERSION"
    fi
  done
  if [ "$(scripts/published-digests.sh "$TABLE" | head -n 1)" != "$VERSION" ]; then
    versions_ok=0
    check_failed "$TABLE is not at $VERSION" "run: scripts/set-version.sh $VERSION"
  fi
  if [ "$versions_ok" -eq 1 ]; then ok "Cargo.toml, guest/Cargo.toml, both lock files and $TABLE are at $VERSION"; fi
  if [ ! -f "$NOTES" ]; then
    check_failed "$NOTES is missing" "the release-prep skill writes it"
  elif grep -nE 'TODO|TBD|FIXME|XXX' "$NOTES" > "$TMP/placeholders"; then
    check_failed "$NOTES still has placeholders:" "$(cat "$TMP/placeholders")"
  else
    ok "$NOTES is written"
  fi
  check_audit
  if grep -lF -e "$SERIES" docs/blog/*.md > /dev/null 2>&1; then
    ok "a blog post in docs/blog mentions $SERIES"
  else
    warn "no blog post in docs/blog mentions $SERIES (not required)"
  fi
}

# The dependency audit the release workflow's `verify` job runs on the
# tagged source, here before anything is published (deny.toml).
check_audit() {
  if ! command -v cargo-deny > /dev/null; then
    check_failed "cargo-deny is not installed, so the dependencies cannot be audited" "run: make setup"
    return
  fi
  local dir failed=0
  for dir in . guest; do
    if ! (cd "$dir" && cargo deny --locked --config "$ROOT/deny.toml" check advisories bans sources) > "$TMP/audit.log" 2>&1; then
      failed=1
      check_failed "the dependency audit failed for $dir/Cargo.lock:" "$(tail -n 40 "$TMP/audit.log")" \
        "update the dependency on $BRANCH, or see deny.toml"
    fi
  done
  if [ "$failed" -eq 0 ]; then ok "no known advisory, yanked crate or source outside crates.io in either lock file"; fi
}

# --- crates.io ----------------------------------------------------------------

# Hook authors build on these, published at the release's version only once
# the release is verified, so crates.io never has a version aw has not
# released. In dependency order: each requires the ones before it exactly.

# Whether crate $1 is on crates.io at VERSION. Returns 2 when crates.io
# cannot be asked.
crate_published() {
  local code
  code=$(curl -s -o /dev/null -w '%{http_code}' --retry 2 -A "$CRATES_UA" \
    "$CRATES_IO/api/v1/crates/$1/$VERSION" || true)
  case $code in
    200) return 0 ;;
    404) return 1 ;;
    *) return 2 ;;
  esac
}

# Sets PENDING to the crates not yet on crates.io at VERSION. Fails when
# crates.io cannot be asked.
find_pending_crates() {
  local name
  PENDING=""
  for name in $CRATES; do
    if crate_published "$name"; then
      :
    elif [ $? -eq 1 ]; then
      PENDING="$PENDING $name"
    else
      return 1
    fi
  done
  PENDING=${PENDING# }
}

# The token `cargo login` saved, or nothing when cargo keeps it elsewhere.
cargo_token() {
  local home=${CARGO_HOME:-$HOME/.cargo} file
  for file in "$home/credentials.toml" "$home/credentials"; do
    [ -f "$file" ] || continue
    sed -n '/^\[registry\]/,/^\[/s/^token *= *"\(.*\)"$/\1/p' "$file" | head -n 1
    return
  done
}

# Checks that cargo can publish the crates in PENDING: the `cargo login`
# token still stands on crates.io, and its account owns those crates that
# exist. A token cargo keeps in a credential provider cannot be read here,
# so it is left to `cargo publish`.
check_crates_auth() {
  local token login name code
  token=$(cargo_token)
  if [ -z "$token" ]; then
    warn "no token in ${CARGO_HOME:-$HOME/.cargo}/credentials.toml to check: publishing to crates.io at the end uses the login cargo has (run cargo login if it has none)"
    return
  fi
  # The token goes to crates.io only, from a file rather than the command line.
  (umask 077 && printf 'Authorization: %s\n' "$token" > "$TMP/crates-auth")
  code=$(curl -s -o "$TMP/me" -w '%{http_code}' --retry 2 -A "$CRATES_UA" -H @"$TMP/crates-auth" \
    "$CRATES_IO/api/v1/me" || true)
  rm -f "$TMP/crates-auth"
  # A token with endpoint scopes, such as publish-new and publish-update,
  # authenticates but may not read /me: crates.io refuses it with a 403
  # other than "authentication failed", which only a bad token gets.
  case $code in
    200) login=$(grep -o '"login":"[^"]*"' "$TMP/me" | head -n 1 | cut -d'"' -f4 || true) ;;
    401 | 403)
      if [ "$code" = 401 ] || grep -q '"authentication failed"' "$TMP/me"; then
        check_failed "crates.io does not accept the token \`cargo login\` saved: it has expired or been revoked" \
          "make a new one at $CRATES_IO/settings/tokens with the publish-new and publish-update scopes, then run: cargo login"
        return
      fi
      login=""
      ;;
    *)
      check_failed "cannot check your crates.io login (HTTP ${code:-none})" "check your connection, then run this again"
      return
      ;;
  esac
  if [ -z "$login" ]; then
    ok "crates.io accepts the token \`cargo login\` saved, to publish ${PENDING// /, } at the end"
    # A scoped token cannot say whose it is, so owners cannot be compared.
    for name in $PENDING; do
      code=$(curl -s -o /dev/null -w '%{http_code}' --retry 2 -A "$CRATES_UA" "$CRATES_IO/api/v1/crates/$name" || true)
      if [ "$code" = 200 ]; then
        warn "$name is on crates.io, and a scoped token cannot say whose it is: if you do not own it, cargo publish will refuse it at the end"
      fi
    done
    return
  fi
  ok "cargo is logged in to crates.io as $login, to publish ${PENDING// /, } at the end"
  for name in $PENDING; do
    code=$(curl -s -o "$TMP/owners" -w '%{http_code}' --retry 2 -A "$CRATES_UA" \
      "$CRATES_IO/api/v1/crates/$name/owner_user" || true)
    # A crate not on crates.io yet is new: its first publish makes $login its owner.
    if [ "$code" = 200 ] && ! grep -qF "\"login\":\"$login\"" "$TMP/owners"; then
      check_failed "your crates.io account $login does not own $name, so it cannot publish it" \
        "an owner adds you with: cargo owner --add $login $name"
    elif [ "$code" != 200 ] && [ "$code" != 404 ]; then
      check_failed "cannot read the owners of $name from crates.io (HTTP ${code:-none})" "run this again"
    fi
  done
}

check_crates_io() {
  if ! find_pending_crates; then
    check_failed "cannot reach crates.io to see which crates are published" "check your connection, then run this again"
    return
  fi
  if [ -z "$PENDING" ]; then
    ok "${CRATES// /, } are already on crates.io at $VERSION"
    return
  fi
  if ! command -v cargo > /dev/null; then
    check_failed "cargo is not installed, so ${PENDING// /, } cannot be published to crates.io"
    return
  fi
  check_crates_auth
}

# Publishes the crates not yet on crates.io from the tagged source.
publish_crates() {
  local commit=$1 name tree="$TMP/crates"
  find_pending_crates || stop "cannot reach crates.io to see which crates are published" \
    "check your connection, then run this again"
  for name in $CRATES; do
    case " $PENDING " in *" $name "*) ;; *) ok "$name $VERSION is already on crates.io" ;; esac
  done
  [ -n "$PENDING" ] || return 0
  git worktree add --quiet --detach "$tree" "$commit"
  for name in $PENDING; do
    say "publishing $name $VERSION from $TAG"
    # cargo waits until crates.io serves each crate, so the next can need it.
    if ! (cd "$tree/guest" && cargo publish --quiet --package "$name"); then
      git worktree remove --force "$tree"
      stop "cargo publish failed for $name" \
        "for an expired token, run cargo login; then run this again: published crates are skipped" \
        "the tag cannot change: a problem in the tagged source is fixed on main and released as $SERIES.$((${VERSION##*.} + 1))"
    fi
    ok "published https://crates.io/crates/$name/$VERSION"
  done
  git worktree remove --force "$tree"
}

# --- run --------------------------------------------------------------------

release_run() {
  printf '%sReleasing aw %s from %s%s\n' "$BOLD" "$VERSION" "$REPO" "$RESET"

  step "Preflight"
  COLLECT=1
  local tag_commit="" pr="" number state url head merge_commit
  if check_tools; then
    check_github_setup
    check_registry
    tag_commit=$(remote_tag_commit)
    pr=$(pr_fields)
  fi
  check_crates_io
  IFS=$TAB read -r number state url head merge_commit <<< "${pr:-}"
  if [ -n "$tag_commit" ]; then
    ok "$TAG is already pushed, at ${tag_commit:0:12}: following its release"
  elif [ "${state:-}" = MERGED ]; then
    ok "the release pull request is merged: tagging it"
  else
    check_release_branch
  fi
  COLLECT=0
  if [ "$PROBLEMS" -gt 0 ]; then
    stop "preflight found $PROBLEMS problem(s), listed above; nothing has been changed"
  fi

  step "Push $BRANCH"
  if [ -n "$tag_commit" ] || [ "${state:-}" = MERGED ]; then
    ok "already merged"
  else
    local remote
    remote=$(remote_branch_commit)
    if [ -z "$remote" ] || git merge-base --is-ancestor "$remote" HEAD 2> /dev/null; then
      if [ "$remote" != "$(git rev-parse HEAD)" ]; then git push --quiet --set-upstream origin "$BRANCH"; fi
      ok "origin/$BRANCH is at $(git rev-parse --short=12 HEAD)"
    elif git fetch --quiet origin "$BRANCH" && git merge-base --is-ancestor HEAD "origin/$BRANCH"; then
      git merge --quiet --ff-only "origin/$BRANCH"
      ok "caught up with origin/$BRANCH, at $(git rev-parse --short=12 HEAD)"
    else
      stop "$BRANCH and origin/$BRANCH have diverged" "reconcile them, then run this again"
    fi
  fi

  step "Publish the components to ghcr.io"
  if [ -n "$tag_commit" ] || [ "${state:-}" = MERGED ]; then
    ok "already pinned in the merged release"
  elif table_complete "$TABLE"; then
    ok "$TABLE already pins every component at $VERSION"
  else
    local sha run id rstatus conclusion
    sha=$(git rev-parse HEAD)
    run=$(find_run release-components.yml workflow_dispatch "$BRANCH" "$sha")
    if [ -z "$run" ]; then
      say "dispatching release-components on $BRANCH"
      gh workflow run release-components.yml -R "$REPO" --ref "$BRANCH" -f version="$VERSION" > /dev/null
      run=$(await_run release-components.yml workflow_dispatch "$BRANCH" "$sha")
      [ -n "$run" ] || stop "the release-components run did not start within two minutes" \
        "see https://github.com/$REPO/actions/workflows/release-components.yml"
    fi
    IFS=$TAB read -r id rstatus conclusion <<< "$run"
    if [ "$rstatus" = completed ] && [ "$conclusion" != success ]; then
      rerun_failed "$id"
    fi
    if [ "$rstatus" != completed ] || [ "$conclusion" != success ]; then
      watch_run "$id" "release-components" || stop "publishing the components failed" \
        "the next run re-runs the failed jobs; components already published are kept" \
        "a component already on ghcr.io at $VERSION with bytes this commit does not build fails every run: release a new version"
    fi
    # Only a run that succeeded has a table: the run fails when ghcr.io
    # already holds a component with other bytes than it built.
    [ "$(run_state "$id" | cut -f2)" = success ] ||
      stop "the release-components run did not succeed: https://github.com/$REPO/actions/runs/$id"
    gh run download "$id" -R "$REPO" -n published-table -D "$TMP/table" > /dev/null
    pin_digests "$TMP/table/published.rs" "$TMP/pinned.rs" "$TMP/digests"
    confirm_digests "$TMP/digests"
    cp "$TMP/pinned.rs" "$TABLE"
    git add "$TABLE"
    git commit --quiet -m "Pin the components published for $VERSION"
    git push --quiet origin "$BRANCH"
    ok "committed and pushed the pinned digests: $(git rev-parse --short=12 HEAD)"
  fi

  step "Check that the components are public"
  if [ -n "$tag_commit" ] || [ "${state:-}" = MERGED ]; then
    local pinned=${tag_commit:-$merge_commit}
    git fetch --quiet --tags origin main 2> /dev/null || true
    git show "$pinned:$TABLE" > "$TMP/merged.rs"
    check_public_components "$TMP/merged.rs"
  else
    check_public_components "$TABLE"
  fi

  step "Open the release pull request"
  pr=$(pr_fields)
  IFS=$TAB read -r number state url head merge_commit <<< "${pr:-}"
  if [ -n "$tag_commit" ]; then
    ok "already tagged"
  elif [ -z "$pr" ]; then
    {
      cat "$NOTES"
      printf '\n---\n\nOpened by `make release VERSION=%s`, which merges it once CI passes, tags the merge commit and follows the release workflow.\n' "$TAG"
    } > "$TMP/body.md"
    url=$(gh pr create -R "$REPO" --base main --head "$BRANCH" --title "Release $TAG" --body-file "$TMP/body.md")
    pr=$(pr_fields)
    IFS=$TAB read -r number state url head merge_commit <<< "$pr"
    ok "opened $url"
  elif [ "$state" = CLOSED ]; then
    stop "the release pull request was closed without merging: $url" "reopen it, then run this again"
  else
    # Just after a push GitHub may still report the previous head.
    local i
    for i in $(seq 1 12); do
      [ "$state" != OPEN ] || [ "$head" = "$(git rev-parse HEAD)" ] && break
      sleep 5
      pr=$(pr_fields)
      IFS=$TAB read -r number state url head merge_commit <<< "$pr"
    done
    if [ "$state" = OPEN ] && [ "$head" != "$(git rev-parse HEAD)" ]; then
      stop "$url is at ${head:0:12}, not your $BRANCH at $(git rev-parse --short=12 HEAD)" "push $BRANCH, then run this again"
    fi
    ok "$url ($state)"
  fi

  step "Wait for CI on the release commit"
  if [ -n "$tag_commit" ] || [ "$state" = MERGED ]; then
    ok "already merged"
  else
    wait_for_checks "$head"
  fi

  step "Merge the release pull request"
  if [ -n "$tag_commit" ]; then
    ok "already tagged"
  elif [ "$state" = MERGED ]; then
    ok "merged as ${merge_commit:0:12}"
  else
    if ! gh pr merge "$number" -R "$REPO" --merge --match-head-commit "$head" \
      --subject "Release $TAG" > "$TMP/merge.log" 2>&1; then
      stop "GitHub refused to merge $url:" "$(cat "$TMP/merge.log")" \
        "if a review or another check is required, get it, merge the pull request, and run this again"
    fi
    pr=$(pr_fields)
    IFS=$TAB read -r number state url head merge_commit <<< "$pr"
    [ "$state" = MERGED ] && [ -n "$merge_commit" ] || stop "$url is not merged yet"
    ok "merged as ${merge_commit:0:12}"
  fi

  step "Tag $TAG"
  if [ -n "$tag_commit" ]; then
    ok "$TAG is at ${tag_commit:0:12}"
  else
    git fetch --quiet origin main
    local existing
    existing=$(git rev-parse --verify --quiet "refs/tags/$TAG^{commit}" || true)
    if [ -z "$existing" ]; then
      git tag --annotate "$TAG" --message "aw $VERSION" "$merge_commit"
    elif [ "$existing" != "$merge_commit" ]; then
      stop "your local tag $TAG points at ${existing:0:12}, not the merge commit ${merge_commit:0:12}" \
        "delete it with: git tag -d $TAG"
    fi
    git push --quiet origin "refs/tags/$TAG"
    tag_commit=$merge_commit
    ok "pushed $TAG at ${tag_commit:0:12}: the release workflow starts"
  fi

  step "Build, test and publish the release"
  local run id rstatus conclusion
  run=$(await_run release.yml push "$TAG" "$tag_commit")
  [ -n "$run" ] || stop "no release workflow run started for $TAG within two minutes" \
    "see https://github.com/$REPO/actions/workflows/release.yml"
  IFS=$TAB read -r id rstatus conclusion <<< "$run"
  if [ "$rstatus" = completed ] && [ "$conclusion" = success ]; then
    ok "the release workflow already succeeded: https://github.com/$REPO/actions/runs/$id"
  else
    if [ "$rstatus" = completed ]; then rerun_failed "$id"; fi
    watch_run "$id" "release" || stop "the release workflow failed" \
      "a transient failure: run this again to re-run the failed jobs" \
      "a problem in the tagged source: the tag cannot change, so fix it on main and release $SERIES.$((${VERSION##*.} + 1))"
  fi

  step "Verify the published release"
  verify_published "$tag_commit"

  # Only now, so crates.io never has a version aw has not released.
  step "Publish the SDK crates to crates.io"
  publish_crates "$tag_commit"

  local s=$(($(date +%s) - START))
  printf '\n%saw %s is released%s in %dm%02ds.\n' "$BOLD$GREEN" "$VERSION" "$RESET" $((s / 60)) $((s % 60))
  printf "  https://github.com/%s/releases/tag/%s\n  curl --proto '=https' --tlsv1.2 -fsSL %s | sh\n" "$REPO" "$TAG" "$INSTALLER"
  printf '  https://crates.io/crates/aw-sdk/%s\n' "$VERSION"
  if git rev-parse --verify --quiet "refs/heads/$BRANCH" > /dev/null; then
    printf '  %s is merged; delete it when you like: git switch main && git pull && git branch -d %s\n' "$BRANCH" "$BRANCH"
  fi
}

# Waits until the required checks on commit $1 pass. Checks that had
# already failed when this starts, as on a resume, are re-run once.
wait_for_checks() {
  local sha=$1 prev="$TMP/checks.prev" cur="$TMP/checks.cur" waited=0
  local name status conclusion missing failing pending ids id
  printf '\t\t\n' > "$prev"
  ids=$(gh api "repos/$REPO/actions/runs?head_sha=$sha&per_page=50" \
    --jq '.workflow_runs[] | select(.status == "completed" and (.conclusion == "failure" or .conclusion == "cancelled" or .conclusion == "timed_out")) | .id' || true)
  for id in $ids; do rerun_failed "$id"; done
  say "checks on ${sha:0:12}: https://github.com/$REPO/commit/$sha/checks"
  while :; do
    gh api "repos/$REPO/commits/$sha/check-runs?per_page=100" \
      --jq '.check_runs[] | [.name, .status, (.conclusion // "")] | @tsv' > "$cur" 2> /dev/null || cp "$prev" "$cur"
    while IFS=$TAB read -r name status conclusion; do
      [ -n "$name" ] || continue
      case "$status/$conclusion" in
        completed/success | completed/neutral) ok "$name" ;;
        completed/skipped) say "${DIM}skipped $name${RESET}" ;;
        completed/*) bad "$name ($conclusion)" ;;
        *) say "running $name" ;;
      esac
    done < <(grep -Fxv -f "$prev" "$cur" || true)
    cp "$cur" "$prev"
    # Names are compared whole: they hold characters such as parentheses.
    missing=$(awk -F'\t' -v required="$REQUIRED_CHECKS" '
      { seen[$1] = 1 }
      END { n = split(required, names, "|"); for (i = 1; i <= n; i++) if (!(names[i] in seen)) printf ", %s", names[i] }' "$cur")
    pending=$(awk -F'\t' -v required="$REQUIRED_CHECKS" '
      BEGIN { n = split(required, names, "|"); for (i = 1; i <= n; i++) want[names[i]] = 1 }
      ($1 in want) && $2 != "completed" { printf ", %s", $1 }' "$cur")
    failing=$(awk -F'\t' '
      $2 == "completed" && $3 != "success" && $3 != "neutral" && $3 != "skipped" && $3 != "" { printf ", %s", $1 }' "$cur")
    if [ -n "$failing" ]; then
      stop "CI failed on the release commit: ${failing#, }" \
        "https://github.com/$REPO/commit/$sha/checks" \
        "for a flaky failure run this again, which re-runs it; otherwise push a fix to $BRANCH and run this again"
    fi
    if [ -z "$missing" ] && [ -z "$pending" ]; then
      ok "CI passed"
      return 0
    fi
    waited=$((waited + POLL))
    if [ "$waited" -ge 3600 ]; then
      stop "CI has not finished after an hour (waiting on${missing}${pending})"
    fi
    sleep "$POLL"
  done
}

# Checks what anyone downloading the release gets.
verify_published() {
  local commit=$1 assets name
  if ! assets=$(gh release view "$TAG" -R "$REPO" --json isDraft,assets \
    --jq 'if .isDraft then "draft" else (.assets[].name) end' 2> /dev/null); then
    stop "there is no GitHub release for $TAG"
  fi
  [ "$assets" != draft ] || stop "the GitHub release for $TAG is still a draft"
  for name in SHA256SUMS $(for t in $TARGETS; do echo "aw-$VERSION-$t.tar.gz"; done); do
    echo "$assets" | grep -qx "$name" || stop "the release has no $name"
  done
  curl -fsSL --retry 3 -o "$TMP/SHA256SUMS" "https://github.com/$REPO/releases/download/$TAG/SHA256SUMS" ||
    stop "cannot download SHA256SUMS anonymously"
  [ "$(wc -l < "$TMP/SHA256SUMS" | tr -d ' ')" -eq 4 ] || stop "SHA256SUMS does not list four archives"
  ok "the release is public with four archives and SHA256SUMS"
  local latest
  latest=$(gh api "repos/$REPO/releases/latest" --jq .tag_name 2> /dev/null || true)
  [ "$latest" = "$TAG" ] ||
    stop "GitHub's latest release is ${latest:-none}, not $TAG, so the install script would not install it"
  ok "$TAG is the latest release, which $INSTALLER installs"
  git fetch --quiet origin "refs/tags/$TAG:refs/tags/$TAG" 2> /dev/null || true
  git show "$commit:$TABLE" > "$TMP/released.rs"
  local digest series wrong=""
  while read -r name digest; do
    series=$(scripts/ghcr-digest.sh "$OWNER/aw-$name" "$SERIES" || echo missing)
    [ "$series" = "$digest" ] || wrong="$wrong aw-$name"
  done < <(scripts/published-digests.sh "$TMP/released.rs" | tail -n +2)
  [ -z "$wrong" ] || stop "these components' $SERIES tags are not the released ones:$wrong"
  ok "every component's $SERIES tag is the released one"
  wait_until_public
  ok "all $PACKAGE_COUNT aw-* packages on ghcr.io/$OWNER are public"
}

# --- status -------------------------------------------------------------------

release_status() {
  printf '%saw %s%s\n' "$BOLD" "$VERSION" "$RESET"
  local remote tag_commit pr number state url head merge_commit run
  remote=$(remote_branch_commit)
  tag_commit=$(remote_tag_commit)
  pr=$(pr_fields)
  IFS=$TAB read -r number state url head merge_commit <<< "${pr:-}"
  if [ -n "$remote" ]; then ok "origin/$BRANCH at ${remote:0:12}"; else say "origin/$BRANCH not pushed"; fi
  if [ -n "$remote" ]; then
    git fetch --quiet origin "$BRANCH" 2> /dev/null || true
    git show "origin/$BRANCH:$TABLE" > "$TMP/branch.rs" 2> /dev/null || : > "$TMP/branch.rs"
    if table_complete "$TMP/branch.rs"; then ok "components pinned on $BRANCH"; else say "components not pinned on $BRANCH yet"; fi
  fi
  if [ -n "$pr" ]; then ok "pull request $url: $state"; else say "no pull request"; fi
  if [ -n "$tag_commit" ]; then
    ok "$TAG at ${tag_commit:0:12}"
    run=$(find_run release.yml push "$TAG" "$tag_commit")
    if [ -n "$run" ]; then
      ok "release workflow: $(echo "$run" | cut -f2,3 | tr '\t' ' ') https://github.com/$REPO/actions/runs/$(echo "$run" | cut -f1)"
    fi
    if gh release view "$TAG" -R "$REPO" --json isDraft --jq 'if .isDraft then "draft" else "published" end' > "$TMP/rel" 2> /dev/null; then
      ok "GitHub release: $(cat "$TMP/rel")"
    else
      say "no GitHub release yet"
    fi
  else
    say "$TAG not tagged"
  fi
  if ! find_pending_crates; then
    say "cannot reach crates.io"
  elif [ -z "$PENDING" ]; then
    ok "on crates.io at $VERSION: ${CRATES// /, }"
  else
    say "not on crates.io at $VERSION yet: ${PENDING// /, }"
  fi
}

case $MODE in
  run) release_run ;;
  status) release_status ;;
esac
