#!/usr/bin/env bash
# The agent lab (ADR 0016): the agent's components and project tools against real Docker, a real MySQL 8.4,
# PostgreSQL 18 and Redis 8, inside a Docker-in-Docker container. The scenarios are database-deployer's
# tests/integration/lab.sh with the agent's names (compat/dbhost/name-map.toml), and contract.sh is the deployer's
# tenant contract, unchanged. systemctl, ufw and journalctl are stubs, so the parts that need systemd, ufw or a reboot
# are checked on a real server instead (deploy/zenyx-cloud-8/README.md).
#
#   compat/dbhost/lab/lab.sh [--keep]
#     --keep   leave the lab container running (docker exec -it NAME sh; the name is printed)
#
# It needs Docker and the agent built for Linux (make dbhost-agent); COOLIFY_RS_DBHOST_AGENT names another build.
# The lab pulls mysql:8.4, postgres:18 and redis:8-alpine and builds the MySQL tools and PostgreSQL images, so the first
# run takes some minutes. scripts/test.sh runs it only when COOLIFY_RS_TEST_DBHOST=1 is set.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
LAB=${COOLIFY_RS_DBHOST_LAB_NAME:-coolify-dbhost-lab-$$}
KEEP=false
for arg in "$@"; do
  case $arg in
    --keep) KEEP=true ;;
    *)
      echo "unknown option ${arg}" >&2
      exit 64
      ;;
  esac
done

case "$(docker info --format '{{.Architecture}}')" in
  x86_64 | amd64) ARCH=x86_64 ;;
  aarch64 | arm64) ARCH=aarch64 ;;
  *)
    echo "the lab runs on x86_64 or aarch64 Docker hosts" >&2
    exit 1
    ;;
esac
AGENT=${COOLIFY_RS_DBHOST_AGENT:-${ROOT}/target/dbhost-agent/coolify-dbhost-${ARCH}}
if [[ ! -x $AGENT ]]; then
  echo "no agent at ${AGENT}: run make dbhost-agent first" >&2
  exit 1
fi

cleanup() {
  if [[ $KEEP == false ]]; then docker rm --force --volumes "$LAB" >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

docker rm --force --volumes "$LAB" >/dev/null 2>&1 || true
echo "lab container: ${LAB}"
docker run --detach --privileged --name "$LAB" --env DOCKER_TLS_CERTDIR= \
  -v "${AGENT}:/usr/local/sbin/coolify-dbhost:ro" -v "${ROOT}/compat/dbhost/lab:/lab:ro" docker:dind >/dev/null
for _ in $(seq 1 60); do
  if docker exec "$LAB" docker info >/dev/null 2>&1; then break; fi
  sleep 1
done

docker exec -i "$LAB" sh -s <<'SETUP'
set -e
apk add --quiet --no-progress bash coreutils findutils openssl jq iproute2 util-linux gawk sed grep procps iptables ip6tables >/dev/null
for tool in systemctl ufw journalctl; do printf '#!/bin/sh\nexit 0\n' >/usr/local/bin/$tool && chmod +x /usr/local/bin/$tool; done
mkdir -p /etc/coolify-dbhost /etc/systemd/system /run/lock /var/lib/coolify-dbhost
cat >/etc/coolify-dbhost/host.env <<ENV
PUBLIC_HOST=db.example.com
MANAGED_MYSQL_ENABLED=true
MANAGED_POSTGRES_ENABLED=false
MYSQL_TRUSTED_SOURCES=203.0.113.7
ENV
chmod 0600 /etc/coolify-dbhost/host.env
# The port guard's unit: the server hardening installs it; here the lab applies the guard itself.
printf '[Unit]\nDescription=lab\n' >/etc/systemd/system/coolify-dbhost-firewall.service
SETUP

lab() { docker exec -i "$LAB" bash -c "set -euo pipefail; $1"; }
step() { printf '\n\033[1m######## %s\033[0m\n' "$*"; }
expect_fail() { # DESCRIPTION COMMAND [REASON] - REASON: text that the refusal must contain
  local out
  if out=$(lab "$2" 2>&1); then
    printf '%s\n' "$out"
    echo "FAIL: expected a refusal: $1" >&2
    exit 1
  fi
  if [[ -n ${3:-} ]] && ! grep -qF -- "$3" <<<"$out"; then
    printf '%s\n' "$out"
    echo "FAIL: refused, but not because of: $3" >&2
    exit 1
  fi
  echo "ok: refused: $1"
}
root_sql() { lab "docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/root.cnf -N -B -e \"$1\""; }
pg_sql() { lab "docker exec -u postgres managed-postgresql psql -X -q -A -t -v ON_ERROR_STOP=1 -d $1 -c \"$2\""; }
# redis_cli PROJECT ARGS...: a command as the project's application, on the port inside the network.
redis_cli() { lab "docker exec -e REDISCLI_AUTH=\"\$(cat /data/redis/$1/password)\" redis-$1 redis-cli --no-auth-warning ${*:2}"; }

step "the agent and the port guard"
lab 'coolify-dbhost version'
lab 'coolify-dbhost firewall apply && coolify-dbhost firewall status'

step "deploy mysql"
lab 'coolify-dbhost deploy mysql'
step "deploy mysql again: nothing changes"
lab 'coolify-dbhost deploy mysql 2>&1 | tee /tmp/second; ! grep -q "issued the server certificate\|pending until the next" /tmp/second'

step "projects"
lab 'coolify-dbhost project create shop'
lab 'coolify-dbhost project create crm mysql --prefix crm_t_'
lab 'coolify-dbhost project list'
lab 'coolify-dbhost project list --json | jq -e "length == 2"'
lab 'coolify-dbhost project show shop mysql | grep -c "^DB_PUBLIC_HOST=db.example.com"'
lab 'test "$(stat -c %a /data/managed-mysql/projects/shop/connection.env)" = 600'
lab 'test "$(stat -c %a /data/managed-mysql/projects/shop/password)" = 400'

step "tests of every project"
lab 'coolify-dbhost project test shop'
lab 'coolify-dbhost project test crm mysql'
expect_fail "a reserved name" 'coolify-dbhost project create postgres'
expect_fail "a prefix that overlaps the prefix of another project" 'coolify-dbhost project create crmx mysql --prefix crm_' 'crm_'
expect_fail "an engine that is off" 'coolify-dbhost project create blog postgresql' 'PostgreSQL'

step "a new password"
lab 'grep "^DB_PASSWORD=" /data/managed-mysql/projects/shop/connection.env >/tmp/before'
lab 'coolify-dbhost project rotate shop && coolify-dbhost project test shop'
lab '! cmp -s /tmp/before <(grep "^DB_PASSWORD=" /data/managed-mysql/projects/shop/connection.env)'

step "MySQL data, and every database, also those of no project"
root_sql 'CREATE TABLE shop.orders (id INT PRIMARY KEY, total INT); INSERT INTO shop.orders VALUES (1, 10), (2, 20); CREATE DATABASE crm_t_one; CREATE DATABASE stray'
lab 'coolify-dbhost project list --all'
lab 'coolify-dbhost project list --all --json | jq -e "(map(select(.engine == \"mysql\" and .database == \"crm_t_one\" and .project == \"crm\" and .kind == \"tenant\")) | length == 1)
  and (map(select(.database == \"crm\" and .kind == \"project\")) | length == 1)
  and (map(select(.database == \"stray\" and .project == \"\" and .kind == \"none\")) | length == 1)"'
lab 'coolify-dbhost project list --json | jq -e "map(select(.project == \"crm\")) | .[0].databases == 2"'

step "deploy mysql again with projects: they stay as they are"
lab 'coolify-dbhost deploy mysql'
lab 'coolify-dbhost project test shop && coolify-dbhost project test crm'
root_sql 'SELECT COUNT(*) FROM shop.orders' | grep -cx 2

step "xSolux: every statement it runs for a paying tenant, as it runs it"
lab 'coolify-dbhost project create xsolux mysql --prefix xsolux_t_ && /lab/contract.sh xsolux'

step "MySQL off: the container goes, the data stays"
lab 'sed -i "s/^MANAGED_MYSQL_ENABLED=true/MANAGED_MYSQL_ENABLED=false/" /etc/coolify-dbhost/host.env && coolify-dbhost deploy mysql'
lab '! docker ps -a --format "{{.Names}}" | grep -cx managed-mysql && test -d /data/managed-mysql/data/shop'
lab 'sed -i "s/^MANAGED_MYSQL_ENABLED=false/MANAGED_MYSQL_ENABLED=true/" /etc/coolify-dbhost/host.env && coolify-dbhost deploy mysql && coolify-dbhost project test shop'
root_sql 'SELECT COUNT(*) FROM shop.orders' | grep -cx 2


step "PostgreSQL on"
lab 'sed -i "s/^MANAGED_POSTGRES_ENABLED=false/MANAGED_POSTGRES_ENABLED=true/" /etc/coolify-dbhost/host.env && coolify-dbhost deploy postgresql'
step "deploy postgresql again: nothing changes"
lab 'coolify-dbhost deploy postgresql 2>&1 | tee /tmp/second; ! grep -q "issued the server certificate\|pending until the next\|PostgreSQL restarted" /tmp/second'

step "PostgreSQL projects"
lab 'coolify-dbhost project create blog postgresql --extensions pg_trgm,vector --connections 20'
lab 'coolify-dbhost project create shop postgresql'
lab 'coolify-dbhost project show blog postgresql | grep -c "^DATABASE_URL=postgresql://blog:.*@managed-postgresql:5432/blog?sslmode=verify-full"'
lab 'test "$(stat -c %a /data/managed-postgresql/projects/blog/connection.env)" = 600'
lab 'test "$(stat -c %a /data/managed-postgresql/projects/blog/password)" = 400'
pg_sql blog "SELECT extname FROM pg_extension ORDER BY 1" | grep -cx vector
pg_sql postgres "SELECT rolconnlimit FROM pg_roles WHERE rolname = 'blog'" | grep -cx 20
lab 'coolify-dbhost project test blog postgresql && coolify-dbhost project test shop postgresql'
lab 'coolify-dbhost project test shop mysql'
expect_fail "an extension that is not offered" 'coolify-dbhost project create news postgresql --extensions plpython3u' 'plpython3u'

step "PostgreSQL: a new password"
lab 'grep "^PGPASSWORD=" /data/managed-postgresql/projects/blog/connection.env >/tmp/before'
lab 'coolify-dbhost project rotate blog postgresql && coolify-dbhost project test blog postgresql'
lab '! cmp -s /tmp/before <(grep "^PGPASSWORD=" /data/managed-postgresql/projects/blog/connection.env)'

step "PostgreSQL data, and every database, also those of no project"
pg_sql blog "CREATE TABLE items (id int PRIMARY KEY); INSERT INTO items VALUES (1), (2)"
pg_sql postgres "CREATE DATABASE stray_pg"
lab 'coolify-dbhost project list --all'
lab 'coolify-dbhost project list --all --json | jq -e "(map(select(.engine == \"postgresql\" and .database == \"blog\" and .project == \"blog\")) | length == 1)
  and (map(select(.engine == \"postgresql\" and .database == \"stray_pg\" and .project == \"\" and .kind == \"none\")) | length == 1)
  and (map(select(.engine == \"mysql\" and .database == \"shop\")) | length == 1)"'

step "deploy postgresql again with projects: they stay as they are"
lab 'coolify-dbhost deploy postgresql'
lab 'coolify-dbhost project test blog postgresql && coolify-dbhost project test shop postgresql'
pg_sql blog "SELECT count(*) FROM items" | grep -cx 2

step "PostgreSQL off: the container goes, the data stays"
lab 'sed -i "s/^MANAGED_POSTGRES_ENABLED=true/MANAGED_POSTGRES_ENABLED=false/" /etc/coolify-dbhost/host.env && coolify-dbhost deploy postgresql'
lab '! docker ps -a --format "{{.Names}}" | grep -cx managed-postgresql && test -d /data/managed-postgresql/data'
lab 'sed -i "s/^MANAGED_POSTGRES_ENABLED=false/MANAGED_POSTGRES_ENABLED=true/" /etc/coolify-dbhost/host.env && coolify-dbhost deploy postgresql && coolify-dbhost project test blog postgresql'
pg_sql blog "SELECT count(*) FROM items" | grep -cx 2

step "deploy redis (no projects yet)"
lab 'coolify-dbhost deploy redis'

step "Redis projects"
lab 'coolify-dbhost project create shop redis'
lab 'coolify-dbhost project create crm redis --cache --memory 128'
lab 'coolify-dbhost project show shop redis | grep -c "^REDIS_TLS_URL=rediss://"'
lab 'test "$(stat -c %a /data/redis/shop/connection.env)" = 600'
lab 'coolify-dbhost project test shop redis && coolify-dbhost project test crm redis'
lab 'coolify-dbhost project list --json | jq -e "map(select(.engine == \"redis\")) | length == 2"'
lab 'docker inspect -f "{{.HostConfig.Memory}}" redis-crm | grep -cx 134217728'
expect_fail "opening Redis to the internet" 'coolify-dbhost project allow shop 0.0.0.0/0'
expect_fail "a memory limit for an engine without one" 'coolify-dbhost project create news mysql --memory 64' 'only for Redis'

step "Redis: data, rotation, access from outside, resize"
redis_cli shop SET kept value | grep -cx OK
lab 'grep "^REDIS_PASSWORD=" /data/redis/shop/connection.env >/tmp/before'
lab 'coolify-dbhost project rotate shop redis && coolify-dbhost project test shop redis'
lab '! cmp -s /tmp/before <(grep "^REDIS_PASSWORD=" /data/redis/shop/connection.env)'
redis_cli shop GET kept | grep -cx value
lab 'coolify-dbhost project allow shop 198.51.100.0/24 && coolify-dbhost firewall list | grep -c "198.51.100.0/24"'
lab 'docker port redis-shop | grep -c ":26379$"'
lab 'coolify-dbhost project show shop redis | grep -c "^REDIS_PUBLIC_URL=rediss://.*@db.example.com:26379/0$"'
lab 'coolify-dbhost project allow crm 203.0.113.0/24 && docker port redis-crm | grep -c ":26380$"'
lab 'coolify-dbhost project deny shop && ! coolify-dbhost firewall list | grep -q 198.51.100 && ! docker port redis-shop | grep -q 26379'
lab 'coolify-dbhost project deny crm'
lab 'coolify-dbhost project resize shop 192 && docker inspect -f "{{.HostConfig.Memory}}" redis-shop | grep -cx 201326592'
redis_cli shop EVAL "'for i = 1, 40 do redis.call(\"SET\", \"fill:\" .. i, string.rep(\"x\", 1048576)) end return 1'" 0 | grep -cx 1
expect_fail "a limit below the data of a durable Redis" 'coolify-dbhost project resize shop 48' 'needs a limit of at least'
lab 'docker inspect -f "{{.HostConfig.Memory}} {{.State.Health.Status}}" redis-shop | grep -cx "201326592 healthy"'
redis_cli shop EVAL "'for i = 1, 40 do redis.call(\"DEL\", \"fill:\" .. i) end return 1'" 0 | grep -cx 1

step "deploy redis again with projects: the data stays"
lab 'coolify-dbhost deploy redis'
lab 'coolify-dbhost project test shop redis && coolify-dbhost project test crm redis'
redis_cli shop GET kept | grep -cx value
lab 'coolify-dbhost project list --all --json | jq -e "map(select(.engine == \"redis\" and .database == \"redis-shop\" and .project == \"shop\")) | length == 1"'

# restic_dump RUN ITEM FILE: one part of a backup as it is stored, read with the key on this server, into FILE.
restic_dump() {
  lab "docker run --rm --network none -v /etc/coolify-dbhost/backup.key:/run/backup.key:ro \
    -v /var/backups/coolify-dbhost/restic:/repository:ro -e RESTIC_PASSWORD_FILE=/run/backup.key \
    -e RESTIC_REPOSITORY=/repository coolify-dbhost/restic:0.20.0 dump --no-lock --quiet --tag run:$1 --path /$2 latest /$2 >$3"
}
safety_run() { lab 'coolify-dbhost backup list --json | jq -r "[.[] | select(.repository == \"server\") | .runs[] | select(.status == \"safety\") | .run][0]"'; }

step "backups on this server: the key, the repository, PostgreSQL's WAL archive"
lab 'echo BACKUP_LOCAL_ENABLED=true >>/etc/coolify-dbhost/host.env && coolify-dbhost deploy backups 2>&1 | tee /tmp/backups'
lab 'grep -c "generated the backup key" /tmp/backups && grep -c "pgBackRest check passed" /tmp/backups'
lab 'test "$(stat -c %a /etc/coolify-dbhost/backup.key)" = 400 && test -f /var/backups/coolify-dbhost/restic/config'
pg_sql postgres "SHOW archive_command" | grep -cx "pgbackrest --stanza=main archive-push %p"
lab 'grep -cx "ExecStart=/usr/local/lib/coolify-dbhost/coolify-dbhost backup run" /etc/systemd/system/coolify-dbhost-backup.service'
lab 'grep -cx "OnCalendar=.*" /etc/systemd/system/coolify-dbhost-backup.timer && ! grep -q "@@" /etc/systemd/system/coolify-dbhost-backup.timer'
step "deploy backups again: the key and the repository stay"
lab 'sha256sum /etc/coolify-dbhost/backup.key >/tmp/key && coolify-dbhost deploy backups 2>&1 | tee /tmp/second; ! grep -q "generated the backup key" /tmp/second && sha256sum -c /tmp/key'

step "a backup to this server: every part, then the retention"
lab 'coolify-dbhost backup run 2>&1 | tee /tmp/run'
lab 'grep -c "server: backups of the last [0-9]* days" /tmp/run && grep -c "pgBackRest repo1: full backup" /tmp/run'
lab 'test -s /var/lib/coolify-dbhost/backup-last-success'
lab 'coolify-dbhost backup list'
lab 'coolify-dbhost backup show latest'
lab 'coolify-dbhost backup show latest --json | jq -e ".status == \"complete\" and (.errors | length == 0)
  and (.items | map(.item) | index(\"files\") and index(\"managed-mysql/full\") and index(\"managed-mysql/accounts\")
    and index(\"managed-postgresql/blog\") and index(\"managed-postgresql/globals\") and index(\"redis/shop\"))
  and (.items | map(.item) | index(\"redis/crm\")) == null"'
lab 'coolify-dbhost backup pitr'
lab 'coolify-dbhost backup pitr --json | jq -e "(.postgresql.repos | length == 1) and .postgresql.repos[0].repo == \"server\""'
expect_fail "a backup name that is not one" 'coolify-dbhost backup show ../etc' 'is not a backup'
step "a second backup: both are listed, newest first"
lab 'coolify-dbhost backup run'
lab 'coolify-dbhost backup list --json | jq -e "map(select(.repository == \"server\")) | .[0].runs | length == 2 and .[0].run > .[1].run and all(.status == \"complete\")"'
lab 'coolify-dbhost backup free-space'

step "the check: a share of the repository, a test restore, the WAL archive, a point in time"
lab 'coolify-dbhost backup verify 2>&1 | tee /tmp/verify'
lab 'grep -c "the repository is consistent" /tmp/verify && grep -c "pgBackRest: the WAL archive works" /tmp/verify'
lab 'grep -c "is restorable" /tmp/verify && test -s /var/lib/coolify-dbhost/backup-last-verified'

step "delete with a safety copy, and the copy restores"
pg_sql blog "INSERT INTO items VALUES (3)"
lab 'coolify-dbhost project delete blog postgresql --yes'
pg_sql postgres "SELECT count(*) FROM pg_database WHERE datname = 'blog'" | grep -cx 0
pg_sql postgres "SELECT count(*) FROM pg_roles WHERE rolname = 'blog'" | grep -cx 0
lab 'test ! -e /data/managed-postgresql/projects/blog'
lab 'coolify-dbhost backup list | grep -c " safety$"'
run=$(safety_run)
lab "coolify-dbhost backup show $run --json | jq -e '.status == \"safety\" and (.items | map(.item) | index(\"managed-postgresql/blog\") and index(\"managed-postgresql/globals\"))'"
lab "coolify-dbhost backup verify $run"
restic_dump "$run" managed-postgresql/blog /tmp/blog.pgdump
lab 'test "$(head -c 5 /tmp/blog.pgdump)" = PGDMP'
pg_sql postgres "CREATE DATABASE blog_back"
lab 'docker exec -i -u postgres managed-postgresql pg_restore --no-owner --no-acl --exit-on-error -d blog_back </tmp/blog.pgdump'
pg_sql blog_back "SELECT count(*) FROM items" | grep -cx 3
step "a Redis goes with its data, after its own safety copy"
lab 'coolify-dbhost project delete crm redis --drop --yes'
lab '! docker ps -a --format "{{.Names}}" | grep -cx redis-crm && test ! -e /data/redis/crm'
lab 'coolify-dbhost backup list --json | jq -e "[.[] | select(.repository == \"server\") | .runs[] | select(.status == \"safety\")] | length == 2"'
expect_fail "a Redis delete that would keep the data" 'coolify-dbhost project delete shop redis --yes' 'delete it with --drop'
lab 'coolify-dbhost project test shop redis'

printf '\n\033[32mAll lab checks passed\033[0m\n'
