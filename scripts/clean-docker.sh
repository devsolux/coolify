#!/usr/bin/env bash
# Removes what this repository's scripts and make targets leave in Docker (make clean-all):
#
# - the containers, volumes and networks of the dev Postgres (compose.yaml, Compose project coolify-rs-dev) and of the
#   upstream reference instance (compat/reference, project coolify-rs-reference). scripts/reference-up.sh and
#   scripts/reference-seed.sh set the reference up again, with the secrets compat/reference/secrets keeps;
# - the SSH test host (scripts/testing-host-up.sh), the database host lab (scripts/dbhost-lab-up.sh) and the dev servers
#   of scripts/dev-server-container.sh (coolify-rs-dev-<port>, with their -target and -cargo volumes);
# - the images built here (every tag of coolify-rs, as make image names them, coolify-rs-testing-host and
#   coolify-rs-dbhost-lab) and the release images of ghcr.io/devsolux/coolify-rs.
#
# Everything else on the Docker host stays: images other projects may use too (postgres, redis, coollabsio/coolify),
# Docker's build cache, and other projects' containers, volumes and networks. Running containers are stopped.
#
#   scripts/clean-docker.sh             removes them
#   scripts/clean-docker.sh --dry-run   only lists them
#
# Bash 3.2 (macOS): no mapfile, and no arrays that can be empty under set -u.
set -euo pipefail

dry_run=false
case ${1:-} in
  "") ;;
  --dry-run) dry_run=true ;;
  *) echo "usage: $0 [--dry-run]" >&2; exit 2 ;;
esac

if ! docker info >/dev/null 2>&1; then
  echo "Docker is not running: nothing was removed from it."
  exit 0
fi

# The Compose projects of compose.yaml and compat/reference/compose.yaml. By their labels rather than with
# docker compose down, which needs the reference's secrets file.
projects="coolify-rs-dev coolify-rs-reference"
by_project() { # $1: containers, volumes or networks
  local p
  for p in $projects; do
    case $1 in
      containers) docker ps -a --filter "label=com.docker.compose.project=$p" --format '{{.Names}}' ;;
      volumes) docker volume ls --filter "label=com.docker.compose.project=$p" --format '{{.Name}}' ;;
      networks) docker network ls --filter "label=com.docker.compose.project=$p" --format '{{.Name}}' ;;
    esac
  done
}

# One name a line. Docker allows no spaces in these names.
containers=$({
  by_project containers
  docker ps -a --format '{{.Names}}' | grep -E '^(coolify-rs-testing-host|coolify-rs-dbhost-lab|coolify-rs-dev-[0-9]+)$' || true
} | sort -u)
volumes=$({
  by_project volumes
  docker volume ls --format '{{.Name}}' | grep -E '^coolify-rs-dev-[0-9]+-(target|cargo)$' || true
} | sort -u)
networks=$(by_project networks | sort -u)
images=$(docker images --format '{{.Repository}}:{{.Tag}}' \
  | grep -E '^(coolify-rs|coolify-rs-testing-host|coolify-rs-dbhost-lab|ghcr\.io/devsolux/coolify-rs):' \
  | grep -v ':<none>$' | sort -u || true)

count() { if [[ -n $1 ]]; then printf '%s\n' "$1" | wc -l | tr -d ' '; else echo 0; fi; }

if $dry_run; then
  echo "make clean-all would remove from Docker:"
  for kind in container volume network image; do
    case $kind in
      container) names=$containers ;; volume) names=$volumes ;; network) names=$networks ;; image) names=$images ;;
    esac
    if [[ -n $names ]]; then printf '%s\n' "$names" | sed "s/^/  $kind /"; fi
  done
  if [[ -z $containers$volumes$networks$images ]]; then echo "  nothing"; fi
  exit 0
fi

remove() { # $1: what, $2: names, then the command that takes them
  local what=$1 names=$2
  shift 2
  if [[ -z $names ]]; then return 0; fi
  printf '%s\n' "$names" | xargs "$@" >/dev/null 2>&1 || echo "note: not all $what could be removed from Docker" >&2
}
# Containers first: they hold the volumes, networks and images.
remove containers "$containers" docker rm --force --volumes
remove volumes "$volumes" docker volume rm
remove networks "$networks" docker network rm
remove images "$images" docker image rm
echo "Removed from Docker: $(count "$containers") containers, $(count "$volumes") volumes, $(count "$networks") networks" \
  "and $(count "$images") images of this repository."
