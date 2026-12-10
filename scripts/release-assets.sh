#!/usr/bin/env bash
# Writes the files of a release to a folder: the installer, the upgrade scripts, the Compose files, the environment
# template and versions.json, with their SHA256SUMS. The release workflow publishes this folder as the assets of the
# GitHub release; a mirror or a local build serves it (docs/INSTALL.md). install.sh and upgrade.sh check every file
# they use against SHA256SUMS, and Coolify finds and checks a release by it (ADR 0020).
#
#   scripts/release-assets.sh <folder>
set -euo pipefail
out="${1:?usage: scripts/release-assets.sh <folder>}"
root="$(cd "$(dirname "$0")/.." && pwd)"
files=(install.sh upgrade.sh upgrade-postgres.sh docker-compose.yml docker-compose.prod.yml env.production versions.json)
mkdir -p "$out"
for f in "${files[@]}"; do
    cp "$root/scripts/install/$f" "$out/$f"
done
if command -v sha256sum >/dev/null 2>&1; then
    sum() { sha256sum -- "$@"; }
else
    sum() { shasum -a 256 -- "$@"; }
fi
(cd "$out" && rm -f SHA256SUMS && sum "${files[@]}" >SHA256SUMS.tmp && mv SHA256SUMS.tmp SHA256SUMS)
echo "Release files and SHA256SUMS written to $out"
