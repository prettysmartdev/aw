#!/bin/sh
# Sets aw's version for a release, as the release-prep skill does:
#   scripts/set-version.sh 0.2.0
# Writes it to Cargo.toml and guest/Cargo.toml (whose versions must match:
# `aw new` scaffolds `aw-sdk` at the host's) and to the exact versions the
# guest's published crates require of each other, refreshes both lock files, and
# sets the published-components table to the version with no digests: the
# digests of another version's components are not this one's, and `make
# release` publishes and pins the new ones.
set -eu
version=${1#v}
if ! echo "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "usage: scripts/set-version.sh X.Y.Z" >&2
  exit 2
fi
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

# Only the version line of [workspace.package].
for manifest in Cargo.toml guest/Cargo.toml; do
  awk -v version="$version" '
    /^\[/ { section = $0 }
    section == "[workspace.package]" && /^version = / { $0 = "version = \"" version "\"" }
    { print }' "$manifest" > "$manifest.tmp"
  mv "$manifest.tmp" "$manifest"
done

# The exact versions the crates published to crates.io require of each other.
sed -E "s/^(aw-sdk(-macros)? = \{ path = \"[^\"]*\", version = \"=)[^\"]*\"/\1$version\"/" \
  guest/Cargo.toml > guest/Cargo.toml.tmp
mv guest/Cargo.toml.tmp guest/Cargo.toml

table=crates/aw-data/src/published.rs
sed -e "s/^pub(crate) const VERSION: &str = \"[^\"]*\";\$/pub(crate) const VERSION: \&str = \"$version\";/" \
  -e 's/^\(    ("[a-z0-9-]*", \)Some("[0-9a-f]\{64\}"),/\1None,/' "$table" > "$table.tmp"
mv "$table.tmp" "$table"

if command -v cargo > /dev/null; then
  cargo update --quiet --workspace
  (cd guest && cargo update --quiet --workspace)
else
  echo "set-version.sh: cargo is not installed; run \`cargo update --workspace\` here and in guest/" >&2
fi
echo "aw is now at $version:"
git --no-pager diff --stat -- Cargo.toml guest/Cargo.toml Cargo.lock guest/Cargo.lock "$table"
