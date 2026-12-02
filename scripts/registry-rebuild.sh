#!/usr/bin/env bash
## Rebuilds one version of a registry plugin and checks it (ADR 0010, section 7):
##   1. builds the component from its pinned source commit in its pinned builder image;
##   2. checks that the bytes match the registry's sha256, and that the published download matches too;
##   3. runs `coolify-rs plugin check` on the published component.
##
## Usage: scripts/registry-rebuild.sh <coolify-rs binary> <build folder>
## The build folder is one of `<out>/builds/*` that `coolify-rs plugin review registry --out <out>` writes.
##
## Every value comes from the registry entry, which `plugin review` has already validated (commit and sha256
## are hex, source is a GitHub repository, builder is pinned by digest, paths stay inside the repository).
## They are passed as arguments, never pasted into this script. The build command runs inside the builder
## container, which is the point: it is the reviewed command of the registry entry. Run this only where no
## secret is available.
set -euo pipefail

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <coolify-rs binary> <build folder>" >&2
    exit 2
fi
bin=$1
job=$2
release="$job/release.json"

field() { jq -er "$1" "$release"; }
id=$(field .id)
version=$(field .version)
source=$(field .source)
commit=$(field .commit)
builder=$(field .builder)
dir=$(field .build.dir)
command=$(field .build.command)
artifact=$(field .build.artifact)
sha256=$(field .sha256)
url=$(field .url)

fail() {
    echo "$id $version: $*" >&2
    exit 1
}

# The container writes as root, so the runner cannot always delete this folder; runners are discarded.
work=$(mktemp -d)
echo "$id $version: building $commit in $work"

git init -q "$work/src"
git -C "$work/src" fetch -q --depth 1 -- "$source" "$commit"
git -C "$work/src" -c advice.detachedHead=false checkout -q FETCH_HEAD
[ "$(git -C "$work/src" rev-parse HEAD)" = "$commit" ] || fail "the fetched commit is not $commit"

docker run --rm --security-opt no-new-privileges \
    -v "$work/src:/src" -w "/src/$dir" \
    -- "$builder" sh -c "$command"

built="$work/src/$dir/$artifact"
[ -f "$built" ] || fail "the build did not produce $artifact"
got=$(sha256sum "$built" | cut -d' ' -f1)
[ "$got" = "$sha256" ] || fail "the rebuilt component's sha256 is $got, the registry says $sha256"

# Like coolify-rs itself: HTTPS only, no redirects, at most 20 MiB.
download="$work/download.wasm"
status=$(curl -sS --proto '=https' --max-filesize 20971520 -o "$download" -w '%{http_code}' -- "$url") ||
    fail "the download failed"
[ "$status" = "200" ] || fail "the download answered $status (coolify-rs follows no redirects)"
got=$(sha256sum "$download" | cut -d' ' -f1)
[ "$got" = "$sha256" ] || fail "the published component's sha256 is $got, the registry says $sha256"

"$bin" plugin check "$download" "$job/plugin.toml"
echo "$id $version: reproducible, published bytes match, conformance passed"
