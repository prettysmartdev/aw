#!/usr/bin/env bash
# Installs the pinned actionlint, which `make lint-static` runs, beside the
# cargo tools. Used by `make setup` and by CI's lint job, so both have the
# same version. To raise it, change VERSION and every checksum, from the
# release's actionlint_<version>_checksums.txt.
# Written for bash 3.2, as macOS ships it.
set -euo pipefail

VERSION=1.7.12

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) platform=darwin_arm64 sum=aba9ced2dee8d27fecca3dc7feb1a7f9a52caefa1eb46f3271ea66b6e0e6953f ;;
  Darwin-x86_64) platform=darwin_amd64 sum=5b44c3bc2255115c9b69e30efc0fecdf498fdb63c5d58e17084fd5f16324c644 ;;
  Linux-aarch64) platform=linux_arm64 sum=325e971b6ba9bfa504672e29be93c24981eeb1c07576d730e9f7c8805afff0c6 ;;
  Linux-x86_64) platform=linux_amd64 sum=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8 ;;
  *)
    echo "no pinned actionlint for $(uname -s) $(uname -m): install actionlint $VERSION yourself" >&2
    exit 1
    ;;
esac

bin=${CARGO_HOME:-$HOME/.cargo}/bin
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
archive=actionlint_${VERSION}_$platform.tar.gz
curl -fsSL --retry 3 -o "$tmp/$archive" \
  "https://github.com/rhysd/actionlint/releases/download/v$VERSION/$archive"
(cd "$tmp" && echo "$sum  $archive" | shasum -a 256 -c -)
tar -xzf "$tmp/$archive" -C "$tmp" actionlint
mkdir -p "$bin"
install -m 755 "$tmp/actionlint" "$bin/actionlint"
echo "installed actionlint $VERSION to $bin"
