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
# The labs of database hosts take minutes, so they run only when asked, like the live SSH tests: the SSH lab
# (compat/dbhost/lab/ssh), which crates/coolify-api/tests/database_hosts_ssh.rs sets up through coolify-rs, and the
# agent lab (compat/dbhost/lab), the agent alone against real Docker, MySQL, PostgreSQL and Redis.
if [[ ${COOLIFY_RS_TEST_DBHOST:-} == 1 ]]; then
  ./scripts/dbhost-agent.sh >/dev/null
  ./scripts/dbhost-lab-up.sh
  trap './scripts/dbhost-lab-up.sh --down' EXIT
fi
cargo test --workspace --all-features "$@"
if [[ ${COOLIFY_RS_TEST_DBHOST:-} == 1 ]]; then
  compat/dbhost/lab/lab.sh
fi
