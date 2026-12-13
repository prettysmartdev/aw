#!/bin/sh
# Prints the release version, then one `<name> <digest>` line per component
# of the published-components table (`-` for a component no release has
# published yet):
#   scripts/published-digests.sh [crates/aw-data/src/published.rs]
set -eu
table=${1:-$(dirname "$0")/../crates/aw-data/src/published.rs}
sed -n 's/^pub(crate) const VERSION: &str = "\([^"]*\)";$/\1/p' "$table"
sed -n 's/^    ("\([a-z0-9-]*\)", Some("\([0-9a-f]\{64\}\)"),.*/\1 \2/p; s/^    ("\([a-z0-9-]*\)", None,.*/\1 -/p' "$table"
