#!/usr/bin/env bash
# The pre-push gate (.pre-commit-config.yaml, ADR 0018): what GitHub would otherwise check after the push.
#
# 1. `make check`, unless it already passed on exactly this working tree (scripts/worktree-tree.sh).
#    `make github-push` and `make release` run it just before they push, so it does not run twice.
# 2. `make trivy-fs`: known vulnerabilities in the lockfiles and misconfigured Dockerfiles. It takes seconds,
#    and the advisory database changes between pushes, so it always runs.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

stamp=target/.checked-tree
tree=$(scripts/worktree-tree.sh)
if [[ -f $stamp && $(cat "$stamp") == "$tree" ]]; then
  echo "make check already passed on this working tree ($tree)."
else
  make --no-print-directory check
fi
make --no-print-directory trivy-fs
