#!/usr/bin/env bash
# The agent lab (ADR 0016): the agent's components and project tools against real Docker and a real MySQL 8.4, inside a
# Docker-in-Docker container. The scenarios are database-deployer's tests/integration/lab.sh with the agent's names
# (compat/dbhost/name-map.toml), and contract.sh is the deployer's tenant contract, unchanged. systemctl, ufw and
# journalctl are stubs, so the parts that need systemd, ufw or a reboot are checked on a real server instead
# (deploy/zenyx-cloud-8/README.md).
#
#   compat/dbhost/lab/lab.sh [--keep]
#     --keep   leave the lab container running (docker exec -it NAME sh; the name is printed)
#
# It needs Docker and the agent built for Linux (make dbhost-agent); COOLIFY_RS_DBHOST_AGENT names another build.
# The lab pulls mysql:8.4 and builds the MySQL tools image, so the first run takes some minutes. scripts/test.sh runs it
# only when COOLIFY_RS_TEST_DBHOST=1 is set.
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

printf '\n\033[32mAll lab checks passed\033[0m\n'
