#!/usr/bin/env bash
# Runs the full local verification: fmt, clippy, and all tests against the dev
# Postgres from compose.yaml (started if needed).
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
docker compose up -d --wait postgres >/dev/null
export COOLIFY_RS_TEST_DATABASE_URL="${COOLIFY_RS_TEST_DATABASE_URL:-postgres://coolify_rs:coolify_rs@127.0.0.1:25432/coolify_rs}"
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features "$@"
# The agent lab of database hosts (compat/dbhost/lab): the agent against real Docker, MySQL, PostgreSQL and Redis. It
# takes minutes, so it runs only when asked, like the live SSH tests.
if [[ ${COOLIFY_RS_TEST_DBHOST:-} == 1 ]]; then
  ./scripts/dbhost-agent.sh >/dev/null
  compat/dbhost/lab/lab.sh
fi
