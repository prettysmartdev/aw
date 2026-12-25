#!/bin/sh
# Whether a registry already has <reference>, for the release-components
# workflow, which publishes a component version once:
#   scripts/component-published.sh ghcr.io/prettysmartdev/aw-tools-fs:0.1.0
# Exits 0 when it does, and 2 only when the registry answers that there is
# no such version. Any other failure (a timeout, a registry error, a refused
# login) says nothing about the version: it is retried, and then exits 1
# with oras's error. Needs oras.
set -eu
reference=$1
attempts=4
attempt=1
while :; do
  if error=$(oras manifest fetch "$reference" 2>&1 > /dev/null); then
    exit 0
  fi
  # How oras (1.4.0, which the workflow's pinned setup-oras installs) reports
  # a 404 for the manifest. Should a later oras word it otherwise, this stops
  # the release rather than publish.
  case $error in
    "Error response from registry: "*": $reference: not found") exit 2 ;;
  esac
  if [ "$attempt" -ge "$attempts" ]; then break; fi
  echo "component-published.sh: attempt $attempt of $attempts: $error" >&2
  sleep $((attempt * ${AW_RELEASE_RETRY:-5}))
  attempt=$((attempt + 1))
done
echo "component-published.sh: cannot tell whether $reference is published: $error" >&2
exit 1
