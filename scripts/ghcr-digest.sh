#!/bin/sh
# Prints the SHA-256 of the one application/wasm layer of
# ghcr.io/<repository>:<tag>, fetched anonymously, as the public sees it:
#   scripts/ghcr-digest.sh prettysmartdev/aw-tools-fs 0.1.0
# Exits 2 when the tag cannot be read anonymously: the package does not
# exist, is private, or has no such tag.
set -eu
repository=$1
tag=$2
token=$(curl -fsS "https://ghcr.io/token?scope=repository:$repository:pull&service=ghcr.io" 2>/dev/null |
  sed -n 's/.*"token":"\([^"]*\)".*/\1/p') || true
if [ -z "$token" ]; then
  exit 2
fi
manifest=$(curl -fsS \
  -H "Authorization: Bearer $token" \
  -H "Accept: application/vnd.oci.image.manifest.v1+json" \
  "https://ghcr.io/v2/$repository/manifests/$tag" 2>/dev/null) || exit 2
# One layer per line: the annotations object, if any, splits off on its own
# line and leaves mediaType and digest together.
digest=$(printf '%s' "$manifest" | tr -d ' \n\t\r' | tr '{}' '\n\n' |
  grep '"mediaType":"application/wasm"' |
  grep -o '"digest":"sha256:[0-9a-f]\{64\}"' | head -n 1 | cut -d: -f3 | tr -d '"')
if [ -z "$digest" ]; then
  echo "ghcr-digest.sh: ghcr.io/$repository:$tag has no application/wasm layer" >&2
  exit 1
fi
echo "$digest"
