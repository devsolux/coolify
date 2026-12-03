#!/usr/bin/env bash
# Builds and starts the SSH lab of database hosts (compat/dbhost/lab/ssh) on 127.0.0.1:${COOLIFY_RS_TEST_DBHOST_SSH_PORT:-2224}:
# an Ubuntu 24.04 server, with Docker inside, that coolify-rs sets up as a database host over SSH
# (crates/coolify-api/tests/database_hosts_lab.rs). A fresh server each time: `--down` only removes it.
# Generates a throwaway ed25519 key on first run; it never leaves this machine. Writes the server's host key beside it,
# for coolify-rs to pin.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
dir="$root/compat/dbhost/lab/ssh"
secrets="$root/compat/dbhost/lab/secrets"
key="$secrets/id_ed25519"
port="${COOLIFY_RS_TEST_DBHOST_SSH_PORT:-2224}"
name=coolify-rs-dbhost-lab

docker rm --force --volumes "$name" >/dev/null 2>&1 || true
if [[ ${1:-} == --down ]]; then exit 0; fi

if [[ ! -f "$key" ]]; then
  mkdir -p "$secrets"
  ssh-keygen -q -t ed25519 -N '' -C coolify-rs-dbhost-lab -f "$key"
fi

docker build -q -t "$name" --build-arg "TEST_PUBLIC_KEY=$(cat "$key.pub")" "$dir" >/dev/null
docker run --detach --name "$name" --hostname db-lab --privileged --cgroupns=private \
  -v /var/lib/docker -p "127.0.0.1:$port:22" "$name" >/dev/null
for _ in $(seq 1 60); do
  if docker exec "$name" sh -c 'docker info >/dev/null 2>&1 && test -s /run/sshd.pid'; then break; fi
  sleep 1
done
docker exec "$name" sh -c 'docker info >/dev/null && test -s /run/sshd.pid' || {
  docker logs "$name" >&2
  echo "the lab did not start" >&2
  exit 1
}
# The host key as coolify-rs pins it: type and key, without the comment.
docker exec "$name" cat /etc/ssh/ssh_host_ed25519_key.pub | awk '{ print $1, $2 }' >"$secrets/host_key.pub"
echo "database host lab: 127.0.0.1:$port  key: $key  host key: $secrets/host_key.pub"
