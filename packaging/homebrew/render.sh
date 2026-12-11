#!/bin/sh
# Renders aw.rb.in for VERSION from the release's SHA256SUMS:
#   packaging/homebrew/render.sh 0.1.0 SHA256SUMS > aw.rb
set -eu
version=$1
sums=$2
template=$(dirname "$0")/aw.rb.in
script="/^# /d;s/@VERSION@/$version/g"
for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
  digest=$(awk -v file="aw-$version-$target.tar.gz" '$2 == file { print $1 }' "$sums")
  if [ -z "$digest" ]; then
    echo "render.sh: no digest for aw-$version-$target.tar.gz in $sums" >&2
    exit 1
  fi
  script="$script;s/@SHA256_$target@/$digest/g"
done
sed "$script" "$template"
