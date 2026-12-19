#!/bin/sh
# Prints the SHA-256 of the one application/wasm layer of
# ghcr.io/<repository>:<tag>, fetched anonymously, as the public sees it:
#   scripts/ghcr-digest.sh prettysmartdev/aw-tools-fs 0.1.0
# Exits 2 when the tag cannot be read anonymously: the package does not
# exist, is private, or has no such tag. Exits 1 when the manifest is not
# one aw publishes: exactly one layer, which is application/wasm. Needs jq.
set -eu
repository=$1
tag=$2
token=$(curl -fsS "https://ghcr.io/token?scope=repository:$repository:pull&service=ghcr.io" 2>/dev/null |
  jq -r '.token // empty' 2>/dev/null) || true
if [ -z "$token" ]; then
  exit 2
fi
manifest=$(curl -fsS \
  -H "Authorization: Bearer $token" \
  -H "Accept: application/vnd.oci.image.manifest.v1+json" \
  "https://ghcr.io/v2/$repository/manifests/$tag" 2>/dev/null) || exit 2
# A manifest with a second layer, or one that is not wasm, is not a
# component aw published, whatever its first wasm layer is.
digest=$(printf '%s' "$manifest" | jq -r '
  if (.layers | type) == "array" and (.layers | length) == 1 and .layers[0].mediaType == "application/wasm"
  then .layers[0].digest else empty end' 2>/dev/null) || digest=""
case $digest in
  sha256:*) digest=${digest#sha256:} ;;
  *) digest="" ;;
esac
if ! printf '%s' "$digest" | grep -Eqx '[0-9a-f]{64}'; then
  echo "ghcr-digest.sh: ghcr.io/$repository:$tag is not one application/wasm layer with a SHA-256 digest" >&2
  exit 1
fi
echo "$digest"
