#!/usr/bin/env bash
# Prints the git tree id of the working tree as it is on disk: tracked and untracked files, without the ignored ones.
# It works on a copy of the index, so the real index is never changed.
#
# `make check` records this id when it passes (target/.checked-tree), and scripts/pre-push.sh compares it, so a push
# right after `make check` (as `make github-push` and `make release` do) does not run the checks a second time.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
index=$(mktemp)
trap 'rm -f "$index"' EXIT
real=$(git rev-parse --git-path index)
if [[ -f $real ]]; then
  cp "$real" "$index" # its stat cache keeps `git add` from hashing unchanged files again
else
  rm -f "$index" # git refuses an empty file as an index
fi
GIT_INDEX_FILE=$index git add -A
GIT_INDEX_FILE=$index git write-tree
