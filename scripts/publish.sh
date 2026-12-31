#!/bin/sh
# Publishes a draft from scripts/draft.sh, if the check in RUN passed for it.
# Usage: scripts/publish.sh RUN
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ "$(gh run view "$1" --json conclusion --jq .conclusion)" = success ] || { echo "Run $1 did not pass."; exit 1; }
[ -z "$(git status --porcelain)" ] || { echo "There are uncommitted changes."; exit 1; }
# GitHub's bot publishes the tested files, see .github/workflows/publish.yml.
gh workflow run publish.yml -f "tag=v$version"
for _ in $(seq 60); do
    sleep 3
    state=$(gh release view "v$version" --json isDraft --jq .isDraft 2>/dev/null || true)
    [ "$state" = false ] && break
done
[ "$state" = false ] || { echo "Not published yet, see the Publish workflow."; exit 1; }
# The SideStore entry can be a local commit until now, because it needs the files.
git push -q origin HEAD:main
