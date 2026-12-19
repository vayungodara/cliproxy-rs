#!/usr/bin/env bash
# Replaces the three built-in model catalogs with router-for-me/models at one commit
# (default: main), the sources the model updater downloads (crates/cpa-server/src/model_updater.rs),
# then runs the tests that put each file through the proxy's own catalog check.
#
#   .github/scripts/sync-catalogs.sh [ref]
#
# Run before each release bump and commit the result, naming the printed commit.
set -euo pipefail

ref=${1:-main}
root=$(git rev-parse --show-toplevel)
cd "$root"

sha=$(curl -fsSL -H 'Accept: application/vnd.github.sha' \
    "https://api.github.com/repos/router-for-me/models/commits/$ref")
case $sha in
[0-9a-f][0-9a-f][0-9a-f][0-9a-f]*) ;;
*) echo "could not resolve router-for-me/models $ref" >&2; exit 1 ;;
esac

fetch() {
    curl -fsSL -o "$2" "https://raw.githubusercontent.com/router-for-me/models/$sha/$1"
}
fetch models.json crates/cpa-core/src/registry/models.json
fetch codex_client_models.json crates/cpa-common/src/codex_client_models.json
fetch devin_models.json crates/cpa-core/src/registry/devin_models.json

echo "router-for-me/models $sha"
git diff --stat -- crates/cpa-core/src/registry crates/cpa-common/src/codex_client_models.json

# check_catalog, codex_catalog::validate and devin::validate on the embedded files.
cargo test -p cpa-core --lib registry::tests::models_decode_like_go_model_info
cargo test -p cpa-common --lib codex_catalog::tests::validation_matches_go
cargo test -p cpa-core --lib registry::devin::tests::embedded_catalog_validates
echo "Catalogs valid. Fix tests that assert old model IDs or counts, then commit naming $sha."
