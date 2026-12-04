#!/usr/bin/env bash
## Writes every version of registry/dist in the history of HEAD to <out>/<commit>/index.json and
## index.json.sig, for `coolify-rs plugin review registry --published <out>` (ADR 0015).
##
## The review takes as its base the newest of these indexes that a key compiled into coolify-rs signed, and
## requires registry/dist at HEAD to be exactly that index. So the base is what the registry workflow
## published last, never what the change under review put in registry/dist: a change that also edits, rolls
## back or deletes the index is refused instead of being compared with itself.
##
## Usage: scripts/registry-published.sh <out folder>   (the folder must not exist yet)
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <out folder>" >&2
    exit 2
fi
out=$1
root=$(git rev-parse --show-toplevel)

# A shallow clone hides older indexes, and with them the one published last.
if [ "$(git -C "$root" rev-parse --is-shallow-repository)" != false ]; then
    echo "$0: the clone is shallow; the review needs the whole history (actions/checkout with fetch-depth: 0)" >&2
    exit 1
fi

mkdir -- "$out"
git -C "$root" log --full-history --format=%H HEAD -- registry/dist/index.json registry/dist/index.json.sig |
    while read -r commit; do
        index="$commit:registry/dist/index.json"
        sig="$commit:registry/dist/index.json.sig"
        # A commit that removed the files has no version to offer.
        git -C "$root" cat-file -e "$index" 2>/dev/null || continue
        git -C "$root" cat-file -e "$sig" 2>/dev/null || continue
        mkdir -- "$out/$commit"
        git -C "$root" cat-file blob "$index" >"$out/$commit/index.json"
        git -C "$root" cat-file blob "$sig" >"$out/$commit/index.json.sig"
    done
echo "registry/dist: $(find "$out" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ') published versions in the history"
