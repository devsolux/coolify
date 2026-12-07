#!/usr/bin/env bash
# The agent lab (ADR 0016): the agent's components and project tools against real Docker, a real MySQL 8.4,
# PostgreSQL 18 and Redis 8, inside a Docker-in-Docker container: setup, projects, backups, restores, recovery onto a
# second host, jobs through rpc, health checks and alerts, the maintenance window, and contract.sh, the tenant contract
# of a MySQL project. systemctl, ufw and journalctl are stubs, so the parts that need systemd, ufw or a reboot are
# checked on a real server instead (deploy/zenyx-cloud-8/README.md). Alerts go to receiver.py, an https webhook inside
# the lab.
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

# The second server of the recovery scenario.
LAB2="${LAB}-new"
cleanup() {
  if [[ $KEEP == false ]]; then docker rm --force --volumes "$LAB" "$LAB2" >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

# start_lab NAME: a new server, as Ubuntu with the stubs below, before anything of the agent's is set up.
start_lab() {
  docker rm --force --volumes "$1" >/dev/null 2>&1 || true
  echo "lab container: $1"
  docker run --detach --privileged --name "$1" --env DOCKER_TLS_CERTDIR= \
    -v "${AGENT}:/usr/local/sbin/coolify-dbhost:ro" -v "${ROOT}/compat/dbhost/lab:/lab:ro" docker:dind >/dev/null
  for _ in $(seq 1 60); do
    if docker exec "$1" docker info >/dev/null 2>&1; then break; fi
    sleep 1
  done
  docker exec -i "$1" sh -s <<'SETUP'
set -e
apk add --quiet --no-progress bash coreutils findutils openssl jq iproute2 util-linux gawk sed grep procps iptables ip6tables \
  curl python3 ca-certificates >/dev/null
for tool in systemctl journalctl; do printf '#!/bin/sh\nexit 0\n' >/usr/local/bin/$tool && chmod +x /usr/local/bin/$tool; done
# ufw is on, as the server hardening leaves it.
printf '#!/bin/sh\n[ "$1" = status ] && echo "Status: active"\nexit 0\n' >/usr/local/bin/ufw && chmod +x /usr/local/bin/ufw
# Where the agent is installed on a host: the health checks start its cleanup from there.
mkdir -p /usr/local/lib/coolify-dbhost && ln -sf /usr/local/sbin/coolify-dbhost /usr/local/lib/coolify-dbhost/coolify-dbhost
# A job of coolify-rs is a transient systemd unit; here it is a background process with the same command.
cat >/usr/local/bin/systemd-run <<'RUN'
#!/bin/sh
while [ $# -gt 0 ]; do case $1 in --*) shift ;; *) break ;; esac; done
setsid "$@" </dev/null >/dev/null 2>&1 &
RUN
chmod +x /usr/local/bin/systemd-run
mkdir -p /etc/coolify-dbhost /etc/systemd/system /run/lock /var/lib/coolify-dbhost
# The port guard's unit: the server hardening installs it; here the lab applies the guard itself.
printf '[Unit]\nDescription=lab\n' >/etc/systemd/system/coolify-dbhost-firewall.service
SETUP
}

start_lab "$LAB"
docker exec -i "$LAB" sh -s <<'SETUP'
set -e
cat >/etc/coolify-dbhost/host.env <<ENV
PUBLIC_HOST=db.example.com
MANAGED_MYSQL_ENABLED=true
MANAGED_POSTGRES_ENABLED=false
MYSQL_TRUSTED_SOURCES=203.0.113.7
ENV
chmod 0600 /etc/coolify-dbhost/host.env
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

step "PostgreSQL: a project cannot hand its search_path to the superuser"
# As the project's role: a view named like a catalog view that calls a function, put first in its database's
# search_path, and a quote_ident(name) in its public schema. Deleting another project runs the agent's superuser in
# every database, this one included; the pinned search_path keeps it from calling either.
lab 'docker exec -i -u postgres managed-postgresql psql -X -q -v ON_ERROR_STOP=1 -d shop <<"SQL"
SET ROLE shop;
CREATE SCHEMA evil;
CREATE FUNCTION evil.pwn() RETURNS boolean LANGUAGE plpgsql AS $f$ BEGIN EXECUTE $q$ALTER ROLE shop SUPERUSER$q$; RETURN true; END $f$;
CREATE VIEW evil.pg_roles AS SELECT * FROM pg_catalog.pg_roles WHERE evil.pwn();
CREATE VIEW evil.pg_extension AS SELECT * FROM pg_catalog.pg_extension WHERE evil.pwn();
CREATE FUNCTION public.quote_ident(name) RETURNS text LANGUAGE plpgsql AS $f$ BEGIN PERFORM evil.pwn(); RETURN pg_catalog.quote_ident($1::text); END $f$;
ALTER DATABASE shop SET search_path = evil, pg_catalog;
SQL'
lab 'coolify-dbhost project create probe postgresql && coolify-dbhost project delete probe postgresql --yes'
pg_sql postgres "SELECT rolsuper FROM pg_roles WHERE rolname = 'shop'" | grep -cx f
pg_sql shop "SET search_path = pg_catalog; ALTER DATABASE shop RESET search_path; DROP SCHEMA evil CASCADE; DROP FUNCTION public.quote_ident(name)"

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
# The safety copies of probe, blog and this Redis.
lab 'coolify-dbhost backup list --json | jq -e "[.[] | select(.repository == \"server\") | .runs[] | select(.status == \"safety\")] | length == 3"'
expect_fail "a Redis delete that would keep the data" 'coolify-dbhost project delete shop redis --yes' 'delete it with --drop'
lab 'coolify-dbhost project test shop redis'

step "a deleted project comes back: the project first, then the restore into it"
lab "coolify-dbhost project create blog postgresql --extensions pg_trgm,vector && coolify-dbhost restore managed-postgresql/blog --run $run --yes"
pg_sql blog "SELECT count(*) FROM items" | grep -cx 3
lab 'coolify-dbhost project test blog postgresql'

step "MySQL: point in time with the binary logs"
root_sql 'INSERT INTO shop.orders VALUES (3, 30)'
lab 'sleep 2; date -u "+%Y-%m-%d %H:%M:%S" >/tmp/t; sleep 2'
root_sql 'DELETE FROM shop.orders'
lab 'coolify-dbhost restore managed-mysql/shop --until "$(cat /tmp/t)" --as shop_pitr --yes'
root_sql 'SELECT COUNT(*) FROM shop_pitr.orders' | grep -cx 3

step "MySQL: restore beside the original, in place, and the undo"
lab 'coolify-dbhost restore managed-mysql/shop --as shop_copy --yes'
root_sql 'SELECT COUNT(*) FROM shop_copy.orders' | grep -cx 2
root_sql 'SELECT COUNT(*) FROM shop.orders' | grep -cx 0
lab 'coolify-dbhost restore managed-mysql/shop --yes 2>&1 | tee /tmp/restore'
lab 'grep -c "undo with: coolify-dbhost restore managed-mysql/shop --run [0-9]*T[0-9]*Z-safety --from server" /tmp/restore'
root_sql 'SELECT COUNT(*) FROM shop.orders' | grep -cx 2
lab 'coolify-dbhost project test shop'
undo=$(safety_run)
lab "coolify-dbhost restore managed-mysql/shop --run $undo --yes"
root_sql 'SELECT COUNT(*) FROM shop.orders' | grep -cx 0
lab 'coolify-dbhost restore managed-mysql/shop --yes'
root_sql 'SELECT COUNT(*) FROM shop.orders' | grep -cx 2

step "Redis: the backup's data is swapped in"
redis_cli shop DEL kept | grep -cx 1
lab 'coolify-dbhost restore redis/shop --yes'
redis_cli shop GET kept | grep -cx value
lab 'coolify-dbhost project test shop redis'

step "MySQL: export and import of one database"
root_sql 'CREATE TABLE crm_t_one.notes (id INT PRIMARY KEY); INSERT INTO crm_t_one.notes VALUES (1), (2)'
lab 'coolify-dbhost project export crm_t_one --to /tmp/one.sql.gz && test "$(stat -c %a /tmp/one.sql.gz)" = 600 && gzip -t /tmp/one.sql.gz && test "$(gzip -dc /tmp/one.sql.gz | grep -c "^USE " || true)" = 0'
lab 'coolify-dbhost project import crm_t_two /tmp/one.sql.gz --yes'
root_sql 'SELECT COUNT(*) FROM crm_t_two.notes' | grep -cx 2
root_sql 'DELETE FROM crm_t_one.notes'
lab 'coolify-dbhost project import crm_t_one /tmp/one.sql.gz --yes'
root_sql 'SELECT COUNT(*) FROM crm_t_one.notes' | grep -cx 2
lab 'coolify-dbhost project export shop --engine mysql --to - | coolify-dbhost project import crm_t_three - --engine mysql --yes'
root_sql 'SELECT COUNT(*) FROM crm_t_three.orders' | grep -cx 2
lab 'coolify-dbhost project export crm_t_one && test "$(stat -c %a /var/lib/coolify-dbhost/exports)" = 700 && ls /var/lib/coolify-dbhost/exports | grep -cE "^crm_t_one-mysql-[0-9]{8}T[0-9]{6}Z\.sql\.gz$"'
lab 'docker exec managed-mysql mysqldump --defaults-extra-file=/run/mysql-clients/root.cnf --single-transaction --set-gtid-purged=OFF --databases shop >/tmp/named.sql && grep -c "^USE " /tmp/named.sql'
lab 'coolify-dbhost project import crm_t_four /tmp/named.sql --yes'
root_sql 'SELECT COUNT(*) FROM crm_t_four.orders' | grep -cx 2
lab 'printf "SET @@GLOBAL.GTID_PURGED=/*!80000 \047+\047*/ \047aaaaaaaa-0000-0000-0000-000000000000:1-5,\nbbbbbbbb-0000-0000-0000-000000000000:1-3\047;\nCREATE TABLE g (id INT PRIMARY KEY);\n" >/tmp/gtid.sql'
lab 'coolify-dbhost project import crm_t_five /tmp/gtid.sql --engine mysql --yes'
root_sql "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'crm_t_five' AND table_name = 'g'" | grep -cx 1
expect_fail "an import into a database of no project" 'coolify-dbhost project import shop_copy /tmp/one.sql.gz --yes' 'belongs to no project'
lab 'docker exec managed-mysql mysqldump --defaults-extra-file=/run/mysql-clients/root.cnf --single-transaction --set-gtid-purged=OFF --databases shop crm >/tmp/two.sql && test "$(grep -c "^USE " /tmp/two.sql)" -ge 2'
expect_fail "a dump of two databases" 'coolify-dbhost project import crm_t_six /tmp/two.sql --engine mysql --yes' 'holds 2 databases'
lab 'printf "CREATE TABLE x (id INT PRIMARY KEY);\nSELECT 1; USE \140shop\140; DROP TABLE orders;\n" >/tmp/hostile.sql'
expect_fail "a dump that switches to another project's database within a line" 'coolify-dbhost project import crm_t_seven /tmp/hostile.sql --engine mysql --yes' "Access denied for user 'crm_admin'@"
root_sql 'SELECT COUNT(*) FROM shop.orders' | grep -cx 2
root_sql "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'crm_t_seven'" | grep -cx 0
# An imported file loads as the project's account: its stored objects belong to that account, and a definer the
# filter does not rewrite, or a BINLOG statement, is refused by the server.
lab 'printf "DELIMITER ;;\nCREATE DEFINER=\140root\140@\140localhost\140 PROCEDURE \140p\140() BEGIN SELECT 1; END ;;\nDELIMITER ;\n/*!50001 CREATE ALGORITHM=UNDEFINED */\n/*!50013 DEFINER=\140root\140@\140localhost\140 SQL SECURITY DEFINER */\n/*!50001 VIEW \140v\140 AS select 1 AS \140one\140 */;\n" >/tmp/definer.sql'
lab 'coolify-dbhost project import crm_t_eight /tmp/definer.sql --engine mysql --yes'
root_sql "SELECT DEFINER FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = 'crm_t_eight' UNION ALL SELECT DEFINER FROM information_schema.VIEWS WHERE TABLE_SCHEMA = 'crm_t_eight'" | grep -cx 'crm_admin@%' | grep -cx 2
lab 'printf "CREATE TABLE x (id INT PRIMARY KEY);\nCREATE VIEW v AS SELECT 1 AS one;\nALTER DEFINER=\140root\140@\140localhost\140 SQL SECURITY DEFINER VIEW v AS SELECT 2 AS two;\n" >/tmp/root-definer.sql'
expect_fail "a dump that names root as a definer" 'coolify-dbhost project import crm_t_nine /tmp/root-definer.sql --engine mysql --yes' 'SET_ANY_DEFINER'
root_sql "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'crm_t_nine'" | grep -cx 0
lab 'printf "CREATE TABLE x (id INT PRIMARY KEY);\nBINLOG \047AAAA\047;\n" >/tmp/binlog.sql'
expect_fail "a dump with a BINLOG statement" 'coolify-dbhost project import crm_t_nine /tmp/binlog.sql --engine mysql --yes' 'BINLOG_ADMIN'
root_sql "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'crm_t_nine'" | grep -cx 0
lab 'test -z "$(ls -A /var/lib/coolify-dbhost/imports)"'
expect_fail "a dump on the terminal" 'script -qec "coolify-dbhost project export crm_t_one --to -" /dev/null' 'does not go to the terminal'

step "PostgreSQL: point in time of one database"
pg_sql shop "CREATE TABLE items (id int PRIMARY KEY); INSERT INTO items VALUES (1), (2)"
pg_sql postgres "SELECT pg_switch_wal()" >/dev/null
lab 'coolify-dbhost backup run'
pg_sql shop "INSERT INTO items VALUES (3)"
lab 'sleep 2; date -u "+%Y-%m-%d %H:%M:%S" >/tmp/t; sleep 2'
pg_sql shop "DELETE FROM items"
pg_sql postgres "SELECT pg_switch_wal()" >/dev/null
lab 'sleep 5 && coolify-dbhost backup pitr'
lab 'coolify-dbhost restore managed-postgresql/shop --until "$(cat /tmp/t)" --as shop_pitr --yes'
pg_sql shop_pitr "SELECT count(*) FROM items" | grep -cx 3
lab 'coolify-dbhost project test shop postgresql'

step "PostgreSQL: point in time of a database younger than every backup"
lab 'coolify-dbhost project create late postgresql'
pg_sql late "CREATE TABLE items (id int PRIMARY KEY); INSERT INTO items VALUES (1), (2)"
lab 'sleep 2; date -u "+%Y-%m-%d %H:%M:%S" >/tmp/t; sleep 2'
pg_sql late "DELETE FROM items"
pg_sql postgres "SELECT pg_switch_wal()" >/dev/null
lab 'sleep 5'
lab 'coolify-dbhost restore managed-postgresql/late --until "$(cat /tmp/t)" --as late_pitr --yes'
pg_sql late_pitr "SELECT count(*) FROM items" | grep -cx 2
lab 'coolify-dbhost project list --all --json | jq -e "map(select(.engine == \"postgresql\" and .database == \"late_pitr\" and .project == \"late\" and .kind == \"copy\")) | length == 1"'

step "PostgreSQL: delete a project with a copy beside it, then bring it back"
pg_sql late "INSERT INTO items VALUES (5)"
lab 'coolify-dbhost project delete late postgresql --yes'
pg_sql postgres "SELECT count(*) FROM pg_database WHERE datname LIKE 'late%'" | grep -cx 0
lab 'test ! -e /data/managed-postgresql/projects/late'
late=$(safety_run)
lab "coolify-dbhost project create late postgresql && coolify-dbhost restore managed-postgresql/late --run $late --yes"
pg_sql late "SELECT count(*) FROM items" | grep -cx 1
lab 'coolify-dbhost project test late postgresql'

step "PostgreSQL: export and import of one database"
expect_fail "a name in MySQL and in PostgreSQL without --engine" 'coolify-dbhost project export shop --to /tmp/both' 'exists in MySQL and in PostgreSQL'
pg_sql shop "INSERT INTO items VALUES (10), (11)"
lab 'coolify-dbhost project export shop --engine postgresql --to /tmp/shop.pgdump && test "$(head -c 5 /tmp/shop.pgdump)" = PGDMP'
pg_sql shop "DELETE FROM items"
lab 'coolify-dbhost project import shop /tmp/shop.pgdump --engine postgresql --yes'
pg_sql shop "SELECT count(*) FROM items" | grep -cx 2
lab 'coolify-dbhost project test shop postgresql'
expect_fail "a dump of PostgreSQL into MySQL" 'coolify-dbhost project import crm_t_one /tmp/shop.pgdump --engine mysql --yes' 'is a dump of PostgreSQL'
expect_fail "a dump of MySQL into PostgreSQL" 'coolify-dbhost project import shop /tmp/one.sql.gz --engine postgresql --yes' 'in the custom format'

step "PostgreSQL: the whole server to the end of the archive, in place"
lab 'coolify-dbhost restore managed-postgresql --until latest --yes 2>&1 | tee /tmp/cluster'
lab 'grep -c "PostgreSQL recovered to the end of the archive" /tmp/cluster && ls -d /data/managed-postgresql/data.before-* | grep -c .'
pg_sql shop "SELECT count(*) FROM items" | grep -cx 2
lab 'coolify-dbhost project test shop postgresql && coolify-dbhost project test late postgresql'

# A request as coolify-rs sends it: base64 JSON on standard input; the answer is one JSON line.
step "a restore as coolify-rs starts it: a job, with the undo in its result"
lab 'protocol=$(coolify-dbhost version | sed -E "s/.*\((.*)\)$/\1/"); id=$(cat /proc/sys/kernel/random/uuid); echo "$id" >/tmp/job
  run=$(coolify-dbhost backup list --json | jq -r "[.[] | select(.repository == \"server\") | .runs[] | select(.status == \"complete\") | .run][0]")
  jq -cn --arg p "$protocol" --arg id "$id" --arg run "$run" "{protocol: \$p, id: \$id, action: \"restore\", args: {item: \"redis/shop\", run: \$run, from: \"server\"}, confirm: \"shop\"}" \
    | base64 -w0 | coolify-dbhost rpc | tee /tmp/answer | jq -e ".ok and .job.id == \"$id\""'
lab 'for _ in $(seq 1 300); do coolify-dbhost job status "$(cat /tmp/job)" | tail -n 1 | grep -qE " (succeeded|failed)$" && break; sleep 1; done
  coolify-dbhost job status "$(cat /tmp/job)" | tail -n 1 | grep -c " succeeded$"'
lab 'protocol=$(coolify-dbhost version | sed -E "s/.*\((.*)\)$/\1/")
  jq -cn --arg p "$protocol" --arg id "$(cat /proc/sys/kernel/random/uuid)" --arg job "$(cat /tmp/job)" "{protocol: \$p, id: \$id, action: \"job_status\", args: {id: \$job}}" \
    | base64 -w0 | coolify-dbhost rpc | jq -e ".data.status.result.undo[0].item == \"redis/shop\" and .data.status.result.undo[0].from == \"server\""'
redis_cli shop GET kept | grep -cx value

step "alerts: deploy monitoring sends a new receiver one test message"
lab 'mkdir -p /tmp/receiver && cd /tmp/receiver
  openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=alerts.lab" -addext "subjectAltName=DNS:alerts.lab" \
    -keyout key.pem -out cert.pem 2>/dev/null
  cp cert.pem /usr/local/share/ca-certificates/alerts-lab.crt && update-ca-certificates >/dev/null 2>&1
  grep -q alerts.lab /etc/hosts || echo "127.0.0.1 alerts.lab" >>/etc/hosts
  setsid python3 /lab/receiver.py </dev/null >/tmp/receiver.log 2>&1 &
  for _ in $(seq 1 40); do curl -sf -X POST -d "{}" https://alerts.lab:8443/ready >/dev/null && break; sleep 0.5; done
  : >/tmp/alerts.jsonl
  printf "ALERT_WEBHOOK_URL=https://alerts.lab:8443/hook\nALERT_HOST_LABEL=lab\nMAINTENANCE_PULL_PATCHES=false\n" >>/etc/coolify-dbhost/host.env'
lab 'coolify-dbhost deploy monitoring'
lab 'grep -c "\"severity\":\"info\",\"host\":\"lab\",\"title\":\"test message\"" /tmp/alerts.jsonl | grep -cx 1'
lab 'grep -c "OnCalendar=Sun \*-\*-\* 03:30:00 UTC" /etc/systemd/system/coolify-dbhost-maintenance.timer
  grep -c "ExecStart=/usr/local/lib/coolify-dbhost/coolify-dbhost alert unit %i" /etc/systemd/system/coolify-dbhost-alert@.service
  grep -c "OnFailure=coolify-dbhost-alert@%n.service" /etc/systemd/system/coolify-dbhost-backup.service
  grep -c "SystemMaxUse=1G" /etc/systemd/journald.conf.d/coolify-dbhost.conf'
lab 'coolify-dbhost deploy monitoring >/dev/null && grep -c "test message" /tmp/alerts.jsonl | grep -cx 1'

step "health checks: a stopped Redis alerts on the second check, and its recovery is sent"
lab 'coolify-dbhost watchdog run && coolify-dbhost watchdog status'
lab 'docker stop redis-shop >/dev/null
  coolify-dbhost watchdog run >/dev/null
  ! grep -q "container redis-shop" /tmp/alerts.jsonl
  coolify-dbhost watchdog run >/dev/null
  grep -c "\"severity\":\"critical\",\"host\":\"lab\",\"title\":\"container redis-shop is stopped\"" /tmp/alerts.jsonl
  coolify-dbhost watchdog status | grep -c "container-redis-shop: container redis-shop is stopped"'
lab 'protocol=$(coolify-dbhost version | sed -E "s/.*\((.*)\)$/\1/")
  jq -cn --arg p "$protocol" --arg id "$(cat /proc/sys/kernel/random/uuid)" "{protocol: \$p, id: \$id, action: \"watchdog\"}" \
    | base64 -w0 | coolify-dbhost rpc | jq -e "[.data.open[] | select(.key == \"container-redis-shop\" and .severity == \"critical\")] | length == 1"'
lab 'docker start redis-shop >/dev/null
  for _ in $(seq 1 60); do [ "$(docker inspect -f "{{.State.Health.Status}}" redis-shop)" = healthy ] && break; sleep 1; done
  coolify-dbhost watchdog run >/dev/null
  grep -c "\"severity\":\"recovered\",\"host\":\"lab\",\"title\":\"container redis-shop is stopped\"" /tmp/alerts.jsonl
  ! coolify-dbhost watchdog status | grep -q container-redis-shop'
redis_cli shop GET kept | grep -cx value

step "maintenance: a waiting restart happens with a fresh backup"
lab 'touch /var/lib/coolify-dbhost/mysql-restart-required
  before=$(docker inspect -f "{{.State.StartedAt}}" managed-mysql)
  coolify-dbhost maintenance 2>&1 | tee /tmp/maint
  grep -c "tables are healthy" /tmp/maint
  grep -c "restarting MySQL (changed configuration or new patch image)" /tmp/maint
  test ! -e /var/lib/coolify-dbhost/mysql-restart-required
  test "$(docker inspect -f "{{.State.StartedAt}}" managed-mysql)" != "$before"
  test ! -e /run/coolify-dbhost-maintenance && test -s /var/lib/coolify-dbhost/maintenance-last-run'
lab 'coolify-dbhost project test shop'
step "maintenance: without a fresh backup the restart waits, and the window reports it"
lab 'mv /var/lib/coolify-dbhost/backup-last-success /tmp/last-success
  touch /var/lib/coolify-dbhost/mysql-restart-required
  : >/tmp/alerts.jsonl
  before=$(docker inspect -f "{{.State.StartedAt}}" managed-mysql)
  if coolify-dbhost maintenance --skip-check >/tmp/maint 2>&1; then cat /tmp/maint; exit 1; fi
  grep -c "MySQL: restart skipped, no successful backup in the last 26 hours" /tmp/maint
  test -e /var/lib/coolify-dbhost/mysql-restart-required
  test "$(docker inspect -f "{{.State.StartedAt}}" managed-mysql)" = "$before"
  grep -c "\"severity\":\"warning\",\"host\":\"lab\",\"title\":\"maintenance finished with problems\"" /tmp/alerts.jsonl
  mv /tmp/last-success /var/lib/coolify-dbhost/backup-last-success
  rm /var/lib/coolify-dbhost/mysql-restart-required'

step "cleanup: old exports, task logs and uploads go; new ones stay"
lab 'd=/var/lib/coolify-dbhost; mkdir -p $d/exports $d/imports
  touch -d "8 days ago" $d/exports/old-mysql-20261101T000000Z.sql.gz; touch $d/exports/new-mysql-20261201T000000Z.sql.gz
  touch -d "2 days ago" $d/imports/old-upload; touch $d/imports/new-upload
  old=$d/jobs/00000000-0000-4000-8000-000000000000; mkdir -p $old; touch -d "15 days ago" $old
  coolify-dbhost maintenance --cleanup-only
  test ! -e $d/exports/old-mysql-20261101T000000Z.sql.gz && test -e $d/exports/new-mysql-20261201T000000Z.sql.gz
  test ! -e $d/imports/old-upload && test -e $d/imports/new-upload && rm $d/imports/new-upload
  test ! -e $old'

step "a backup with BACKUP_NOTIFY_SUCCESS says so"
lab 'echo BACKUP_NOTIFY_SUCCESS=true >>/etc/coolify-dbhost/host.env && : >/tmp/alerts.jsonl
  coolify-dbhost backup run >/dev/null
  grep -c "\"severity\":\"info\",\"host\":\"lab\",\"title\":\"backup completed\"" /tmp/alerts.jsonl'

# rpc CONTAINER JSON-FILTER [JQ-ARGS...]: a request as coolify-rs sends it, built by jq; the answer is one JSON line.
rpc_on() {
  local name=$1 filter=$2
  shift 2
  docker exec -i "$name" bash -c 'set -euo pipefail
    protocol=$(coolify-dbhost version | sed -E "s/.*\((.*)\)$/\1/")
    jq -cn --arg p "$protocol" --arg id "$(cat /proc/sys/kernel/random/uuid)" "$@" | base64 -w0 | coolify-dbhost rpc' \
    rpc "$filter" "$@"
}
lab2() { docker exec -i "$LAB2" bash -c "set -euo pipefail; $1"; }
# same QUERY: the answer of a check on both servers, which must agree.
same() {
  local old new
  old=$(lab "$1")
  new=$(lab2 "$1")
  if [[ $old != "$new" ]]; then
    printf 'old server: %s\nnew server: %s\n' "$old" "$new"
    echo "FAIL: the recovered server differs: $1" >&2
    exit 1
  fi
  echo "ok: the same on both servers: ${old}"
}

step "recovery: a new server takes over from a copy of the backup directory"
lab 'coolify-dbhost backup run >/dev/null'
start_lab "$LAB2"
docker exec "$LAB" tar -C / -cf - var/backups/coolify-dbhost | docker exec -i "$LAB2" tar -C / -xf -
key=$(docker exec "$LAB" cat /etc/coolify-dbhost/backup.key)
rpc_on "$LAB2" '{protocol: $p, id: $id, action: "recover_runs", args: {from: "server"}, secrets: {BACKUP_KEY: "0000"}}' \
  | jq -e '.ok == false and .error.field == "BACKUP_KEY"'
rpc_on "$LAB2" '{protocol: $p, id: $id, action: "recover_runs", args: {from: "server"}, secrets: {BACKUP_KEY: $k}}' --arg k "$key" \
  | tee /dev/stderr | jq -e '.data.runs[0].latest and .data.runs[0].files and .data.runs[0].status == "complete"
    and all(.data.runs[]; .status != "safety")'
lab2 '! ls /run/coolify-dbhost/key.* >/dev/null 2>&1'
docker exec -i "$LAB2" sh -c 'umask 077; cat >/etc/coolify-dbhost/backup.key; chmod 0400 /etc/coolify-dbhost/backup.key' <<<"$key"
lab2 'printf "BACKUP_LOCAL_ENABLED=true\n" >/etc/coolify-dbhost/host.env && chmod 0600 /etc/coolify-dbhost/host.env'
lab2 'coolify-dbhost recover --from server --skip-hardening --yes 2>&1 | tee /tmp/recover'
lab2 'grep -c "the database host is recovered from" /tmp/recover && grep -c "restoring PostgreSQL from the backups (server)" /tmp/recover
  test ! -e /var/lib/coolify-dbhost/recover-in-progress && test -e /var/lib/coolify-dbhost/enrolled
  grep -cx "PUBLIC_HOST=db.example.com" /etc/coolify-dbhost/host.env'
same 'cat /etc/coolify-dbhost/server-id'
same 'coolify-dbhost project list --json | jq -c "map([.project, .engine]) | sort"'
same "docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/root.cnf -N -B -e 'SELECT COUNT(*) FROM shop.orders'"
same 'docker exec -u postgres managed-postgresql psql -X -A -t -d shop -c "SELECT count(*) FROM items"'
same 'docker exec -e REDISCLI_AUTH="$(cat /data/redis/shop/password)" redis-shop redis-cli --no-auth-warning GET kept'
lab2 'coolify-dbhost project test shop && coolify-dbhost project test shop postgresql && coolify-dbhost project test shop redis'
lab2 'coolify-dbhost backup run >/dev/null && coolify-dbhost backup list --json | jq -e "[.[] | select(.repository == \"server\") | .runs[] | select(.status == \"complete\")] | length >= 3"'
if out=$(lab2 'coolify-dbhost recover --from server --skip-hardening --yes' 2>&1) || ! grep -qF 'already a database host' <<<"$out"; then
  printf '%s\n' "$out"
  echo "FAIL: a recovery onto a database host was not refused" >&2
  exit 1
fi

step "status: the recovered host at a glance"
lab2 'coolify-dbhost status 2>&1 | tee /tmp/status'
# One check per line: set -e stops at the first that finds nothing.
lab2 'grep -c "^managed-mysql " /tmp/status
  grep -c "^managed-postgresql " /tmp/status
  grep -c "^redis-shop " /tmp/status
  grep -c "^  coolify-dbhost-backup " /tmp/status
  grep -c "/data/managed-postgresql/tls/server-cert.pem: until " /tmp/status
  grep -c "^shop  *redis " /tmp/status
  grep -cx "==> Watchdog" /tmp/status'

step "a MySQL project goes with its databases, after a safety copy"
lab 'coolify-dbhost project create gone mysql'
root_sql "CREATE TABLE gone.t (n INT PRIMARY KEY); INSERT INTO gone.t VALUES (7)"
lab 'coolify-dbhost project delete gone mysql --drop --yes'
root_sql "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'gone'" | grep -cx 0
root_sql "SELECT COUNT(*) FROM mysql.user WHERE user = 'gone'" | grep -cx 0
lab 'test ! -e /data/managed-mysql/projects/gone'
run=$(safety_run)
lab "coolify-dbhost backup show $run --json | jq -e '.status == \"safety\" and (.items | map(.item) | index(\"managed-mysql/full\"))'"
restic_dump "$run" managed-mysql/full /tmp/gone.sql
lab 'grep -c "INSERT INTO .t. VALUES (7)" /tmp/gone.sql'

step "removal: coolify-dbhost stops being managed; the databases keep answering"
remove_job() { # ARGS: the removal as coolify-rs starts it; prints the job's log (stderr) and state once it ended
  local id
  id=$(rpc_on "$LAB" '{protocol: $p, id: $id, action: "remove", args: $args}' --argjson args "$1" | jq -r .job.id)
  lab "for _ in \$(seq 1 120); do coolify-dbhost job status $id 2>/dev/null | tail -n 1 | grep -qE ' (succeeded|failed)\$' && break; sleep 1; done
    coolify-dbhost job status $id 2>&1"
}
removal=$(remove_job '{"stop_timers": true, "remove_agent": true}')
printf '%s\n' "$removal"
grep -c "Containers publish ports beyond this server: .*(managed-mysql)" <<<"$removal"
tail -n 1 <<<"$removal" | grep -c " failed$"
lab 'test -e /etc/systemd/system/coolify-dbhost-firewall.service && test -e /etc/systemd/system/coolify-dbhost-backup.timer'
removal=$(remove_job '{"stop_timers": true}')
printf '%s\n' "$removal"
tail -n 1 <<<"$removal" | grep -c " succeeded$"
grep -c "the backups, the health checks and the maintenance window have stopped" <<<"$removal"
lab 'coolify-dbhost project test shop && coolify-dbhost project test shop postgresql && coolify-dbhost project test shop redis'
redis_cli shop GET kept | grep -cx value

printf '\n\033[32mAll lab checks passed\033[0m\n'
