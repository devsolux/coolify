#!/usr/bin/env bash
# Runs the full local verification: fmt, clippy, and all tests against the dev
# Postgres from compose.yaml (started if needed).
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
docker compose up -d --wait postgres >/dev/null
# Passing tests drop their databases (crates/coolify-db/src/testing.rs); a failed test leaves its own for inspection.
# Those go here an hour later, since the dev Postgres keeps its data on a tmpfs that they would fill. A younger one may
# belong to a test run going on at the same time. Only for this dev Postgres.
if [[ -z ${COOLIFY_RS_TEST_DATABASE_URL:-} ]]; then
  ./scripts/drop-test-databases.sh --stale || echo "note: the test databases of earlier runs could not be removed" >&2
fi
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
