#!/bin/sh
# Writes the GitHub release notes for VERSION to stdout: the notes the
# release-prep skill wrote in docs/releases/vVERSION.md (without their
# title, which becomes the release's), how to install and verify a
# download, and the digest of every component the release pins. GitHub appends the list of merged pull
# requests.
#   scripts/release-notes.sh 0.1.0
set -eu
version=$1
root=$(cd "$(dirname "$0")/.." && pwd)
notes="$root/docs/releases/v$version.md"
repository=${GITHUB_REPOSITORY:-prettysmartdev/aw}
series=${version%.*}

if [ ! -f "$notes" ]; then
  echo "release-notes.sh: $notes is missing; the release-prep skill writes it" >&2
  exit 1
fi

sed '1{/^# /d;}' "$notes" | sed '/./,$!d'
cat <<EOF

## Install

\`\`\`sh
curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
\`\`\`

Or download the archive for your platform below, check it against \`SHA256SUMS\` (\`shasum -a 256 -c SHA256SUMS --ignore-missing\`), and put \`aw\` on your \`PATH\`. Every archive has a build-provenance attestation, which shows that this repository's release workflow built it:

\`\`\`sh
gh attestation verify aw-$version-<target>.tar.gz --repo $repository
\`\`\`

Then \`export ANTHROPIC_API_KEY=...\` and run \`aw\`; see [Getting started](https://github.com/$repository/blob/v$version/docs/00-getting-started.md).

## Components

This release pins its default hooks to these components on \`ghcr.io/prettysmartdev\`, published as \`$version\` and \`$series\`. aw checks every download against these digests. Each component file has a build-provenance attestation too (\`gh attestation verify <file>.wasm --repo $repository\`).

| Component | SHA-256 |
|---|---|
EOF
"$root/scripts/published-digests.sh" "$root/crates/aw-data/src/published.rs" | tail -n +2 |
  while read -r name digest; do
    echo "| \`aw-$name\` | \`$digest\` |"
  done
