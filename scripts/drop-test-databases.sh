#!/usr/bin/env bash
# Drops the test databases in the dev Postgres of compose.yaml: t_ and 16 hex digits, as crates/coolify-db/src/testing.rs
# names them. A passing test drops its own; a failed test leaves its database for inspection, and its comment names the
# test. The dev Postgres keeps its data on a tmpfs, which leftover databases fill.
#
#   scripts/drop-test-databases.sh           every test database (make clean)
#   scripts/drop-test-databases.sh --stale   only those created more than an hour ago (scripts/test.sh): a younger one
#                                            may belong to a test run going on at the same time
#
# Does nothing when Docker or the dev Postgres is not running. Drops no other database.
set -euo pipefail
cd "$(dirname "$0")/.."

age=""
case ${1:-} in
  "") ;;
  # PG_VERSION is written when a database is created.
  --stale) age="AND (pg_stat_file('base/' || oid || '/PG_VERSION')).modification < now() - interval '1 hour'" ;;
  *) echo "usage: $0 [--stale]" >&2; exit 2 ;;
esac

if [[ -z $(docker compose ps --status running --quiet postgres 2>/dev/null) ]]; then
  exit 0
fi

dev_psql() { docker compose exec -T postgres psql -U coolify_rs -d coolify_rs -qAt "$@"; }
where="datname ~ '^t_[0-9a-f]{16}\$' $age"
count=$(dev_psql -c "SELECT count(*) FROM pg_database WHERE $where")
if (( count > 0 )); then
  dev_psql >/dev/null <<SQL
SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', datname) FROM pg_database WHERE $where
\gexec
SQL
  echo "Dropped $count test databases from the dev Postgres."
fi
