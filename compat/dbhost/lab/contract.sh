#!/usr/bin/env bash
# The contract between xSolux and the managed MySQL of this server: every statement that xSolux runs for a paying tenant,
# as xSolux runs it, with a throwaway tenant that is removed again. It proves what xSolux relies on and nothing else, so a
# change of the agent that would break xSolux fails here first.
#
#   compat/dbhost/lab/contract.sh [PROJECT]     as root on the database server; PROJECT defaults to xsolux
#
# The project needs tenant databases: coolify-dbhost project create xsolux mysql --prefix xsolux_t_
# xSolux signs in with the project account (DB_USERNAME of coolify-dbhost project show xsolux mysql) where DigitalOcean
# has doadmin, and gives every tenant a database PREFIX<32 hex> and a user xt_<29 hex> with data rights only.
set -euo pipefail

PROJECT=${1:-xsolux}
CONF="/data/managed-mysql/projects/${PROJECT}/connection.env"
CA=/data/client/ca.pem
IMAGE=mysql:8.4

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}
ok() { printf 'ok    %s\n' "$*"; }
value() { sed -n "s/^${1}=//p" "$CONF"; }

((EUID == 0)) || fail "run as root on the database server"
[[ -r $CONF ]] || fail "no MySQL project ${PROJECT}: coolify-dbhost project create ${PROJECT} mysql --prefix ${PROJECT}_t_"
ADMIN=$(value DB_USERNAME)
ADMIN_PASSWORD=$(value DB_PASSWORD)
PREFIX=$(value TENANT_DATABASE_PREFIX)
[[ -n $PREFIX ]] || fail "project ${PROJECT} has no tenant databases: create it with --prefix ${PROJECT}_t_"

HEX=$(openssl rand -hex 16)
DB="${PREFIX}${HEX}"
RESTORE="${DB}_r1"
USER="xt_${HEX:0:29}"
PASSWORD=$(openssl rand -hex 20)
WORK=$(mktemp -d)

# sql USER PASSWORD SQL - a client on the network of the databases with verified TLS, as xSolux connects. Output and
# errors on standard output; the exit code is the client's.
sql() {
  docker run --rm --network databases -v "${CA}:/ca.pem:ro" --env-file <(printf 'MYSQL_PWD=%s\n' "$2") "$IMAGE" \
    mysql -h managed-mysql -u "$1" --ssl-mode=VERIFY_IDENTITY --ssl-ca=/ca.pem -N -B -e "$3" </dev/null 2>&1 | grep -v '^mysql: \[Warning\]'
  return "${PIPESTATUS[0]}"
}
denied() { # DESCRIPTION ERROR USER PASSWORD SQL - must fail with exactly that error
  local out
  if out=$(sql "$3" "$4" "$5"); then fail "allowed: $1"; fi
  grep -q "ERROR $2" <<<"$out" || fail "$1: expected ERROR $2, got: ${out}"
  ok "refused: $1"
}

cleanup() {
  sql "$ADMIN" "$ADMIN_PASSWORD" "CALL managed.drop_account('${USER}'); DROP DATABASE IF EXISTS \`${RESTORE}\`; DROP DATABASE IF EXISTS \`${DB}\`" >/dev/null 2>&1 || true
  rm -rf -- "$WORK"
}
trap cleanup EXIT

# The cluster: DigitalOcean's API answers these from GET /v2/databases/{id} and its firewall.
cluster=$(sql "$ADMIN" "$ADMIN_PASSWORD" 'SELECT id, status, engine, version FROM managed.cluster') || fail "managed.cluster: ${cluster}"
read -r id status engine version <<<"$cluster"
[[ $id == "$(value DB_CLUSTER_ID)" || -z $(value DB_CLUSTER_ID) ]] || fail "managed.cluster names ${id}, the project ${PROJECT} $(value DB_CLUSTER_ID)"
[[ $status == online && $engine == mysql && $version == 8.4 ]] || fail "managed.cluster: ${cluster}"
ok "managed.cluster: ${id} ${status} ${engine} ${version}"
rules=$(sql "$ADMIN" "$ADMIN_PASSWORD" 'SELECT type, value FROM managed.firewall_rules') || fail "managed.firewall_rules: ${rules}"
ok "managed.firewall_rules: $(awk '{ print $2 }' <<<"$rules" | paste -sd' ' -)"

# Provisioning: the database, its character set, the tenant's own user. A rerun gives the user a new password.
[[ -z $(sql "$ADMIN" "$ADMIN_PASSWORD" "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = '${DB}'") ]] || fail "${DB} exists already"
sql "$ADMIN" "$ADMIN_PASSWORD" "CREATE DATABASE \`${DB}\`; ALTER DATABASE \`${DB}\` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci" >/dev/null || fail "creating ${DB}"
ok "database ${DB} (${#DB} characters)"
sql "$ADMIN" "$ADMIN_PASSWORD" "CALL managed.create_account('${USER}', 'first-password-${HEX}', '${DB}', 'data')" >/dev/null || fail "managed.create_account"
out=$(sql "$ADMIN" "$ADMIN_PASSWORD" "CALL managed.create_account('${USER}', '${PASSWORD}', '${DB}', 'data')") || fail "managed.create_account again: ${out}"
[[ $(cut -f1,3 <<<"$out") == "${USER}"$'\t'"${DB}" ]] || fail "managed.create_account returned: ${out}"
ok "user ${USER} (${#USER} characters), created and given a new password"
denied "the password of the first run" 1045 "$USER" "first-password-${HEX}" 'SELECT 1'

# What xSolux checks after provisioning: USAGE and the four data rights on its own database, nothing else.
grants=$(sql "$USER" "$PASSWORD" 'SHOW GRANTS' | tr -d '\\`') || fail "SHOW GRANTS"
[[ $grants == "GRANT USAGE ON *.* TO ${USER}@%"$'\n'"GRANT SELECT, INSERT, UPDATE, DELETE ON ${DB}.* TO ${USER}@%" ]] || fail "grants: ${grants}"
ok "grants: USAGE, and SELECT, INSERT, UPDATE, DELETE on ${DB}"
denied "a table created by the tenant user" 1142 "$USER" "$PASSWORD" "CREATE TABLE \`${DB}\`.x (id INT PRIMARY KEY)"
denied "another database" 1044 "$USER" "$PASSWORD" "USE \`${PROJECT}\`"
out=$(docker run --rm --network databases --env-file <(printf 'MYSQL_PWD=%s\n' "$PASSWORD") "$IMAGE" \
  mysql -h managed-mysql -u "$USER" --ssl-mode=DISABLED -e 'SELECT 1' </dev/null 2>&1 || true)
grep -q 'ERROR 1045' <<<"$out" || fail "a connection without TLS: ${out}"
ok "refused: a connection without TLS"

# Migrations run as the project account, with primary keys required as on DigitalOcean.
sql "$ADMIN" "$ADMIN_PASSWORD" "CREATE TABLE \`${DB}\`.items (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40) NOT NULL)" >/dev/null || fail "a migration"
denied "a table without a primary key" 3750 "$ADMIN" "$ADMIN_PASSWORD" "CREATE TABLE \`${DB}\`.loose (name VARCHAR(40))"
[[ $(sql "$USER" "$PASSWORD" "INSERT INTO \`${DB}\`.items (name) VALUES ('one'), ('two'); SELECT COUNT(*) FROM \`${DB}\`.items") == 2 ]] || fail "the tenant user cannot use its data"
ok "migration as ${ADMIN}, data as ${USER}"

# tenant:cluster-health
health=$(sql "$ADMIN" "$ADMIN_PASSWORD" "SHOW GLOBAL STATUS LIKE 'Threads_connected'; SELECT @@max_connections") || fail "health: ${health}"
ok "health: $(tr '\t\n' '  ' <<<"$health")"

# Backups: mysqldump as the project account. Without --no-tablespaces it needs PROCESS, which no project gets.
docker run --rm --network databases -v "${CA}:/ca.pem:ro" -v "${WORK}:/work" --env-file <(printf 'MYSQL_PWD=%s\n' "$ADMIN_PASSWORD") "$IMAGE" \
  sh -c 'mysqldump -h managed-mysql -u "$1" --ssl-mode=VERIFY_IDENTITY --ssl-ca=/ca.pem --single-transaction --skip-lock-tables --no-tablespaces --default-character-set=utf8mb4 "$2" >/work/dump.sql 2>/work/err' \
  dump "$ADMIN" "$DB" </dev/null || fail "mysqldump: $(tail -n 1 "${WORK}/err")"
DUMP_ERRORS=$(grep -v '\[Warning\]' "${WORK}/err" || true)
[[ -z $DUMP_ERRORS ]] || fail "mysqldump: ${DUMP_ERRORS%%$'\n'*}"
grep -qF "INSERT INTO \`items\`" "${WORK}/dump.sql" || fail "the dump holds no rows"
ok "mysqldump --single-transaction --no-tablespaces, without errors"

# The owner's restore: a new database beside it, the tenant user's grant on it, the dump loaded as the project account.
sql "$ADMIN" "$ADMIN_PASSWORD" "CREATE DATABASE \`${RESTORE}\`; CALL managed.grant_rights('${USER}', '${RESTORE}', 'data')" >/dev/null || fail "restore database"
docker run --rm -i --network databases -v "${CA}:/ca.pem:ro" --env-file <(printf 'MYSQL_PWD=%s\n' "$ADMIN_PASSWORD") "$IMAGE" \
  mysql -h managed-mysql -u "$ADMIN" --ssl-mode=VERIFY_IDENTITY --ssl-ca=/ca.pem "$RESTORE" <"${WORK}/dump.sql" 2>&1 | grep -v '\[Warning\]' && fail "loading the dump"
[[ $(sql "$USER" "$PASSWORD" "SELECT COUNT(*) FROM \`${RESTORE}\`.items") == 2 ]] || fail "the tenant user cannot read the restored database"
ok "restore into ${RESTORE} (${#RESTORE} characters)"
for attempt in first second; do
  sql "$ADMIN" "$ADMIN_PASSWORD" "CALL managed.revoke_rights('${USER}', '${RESTORE}')" >/dev/null || fail "managed.revoke_rights, ${attempt} time"
done
denied "the replaced database after the revoke" 1044 "$USER" "$PASSWORD" "USE \`${RESTORE}\`"
sql "$ADMIN" "$ADMIN_PASSWORD" "DROP DATABASE \`${RESTORE}\`" >/dev/null || fail "dropping ${RESTORE}"
ok "revoke (twice) and drop of the replaced database"

# Deletion, safe to repeat.
for attempt in first second; do
  sql "$ADMIN" "$ADMIN_PASSWORD" "CALL managed.drop_account('${USER}')" >/dev/null || fail "managed.drop_account, ${attempt} time"
done
denied "the deleted user" 1045 "$USER" "$PASSWORD" 'SELECT 1'
sql "$ADMIN" "$ADMIN_PASSWORD" "DROP DATABASE IF EXISTS \`${DB}\`" >/dev/null || fail "dropping ${DB}"
denied "a database outside ${PREFIX}" 1044 "$ADMIN" "$ADMIN_PASSWORD" "CREATE DATABASE \`other_${HEX}\`"
ok "deletion (twice)"
printf 'xSolux contract passed for project %s (%s)\n' "$PROJECT" "$ADMIN"
