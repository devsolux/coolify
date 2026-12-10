# Installing coolify-rs

coolify-rs installs the way Coolify does: one script, run as root on a server. It installs Docker and OpenSSH if
needed, creates the `/data/coolify` folders, generates secrets and an SSH key for the server, and starts coolify-rs with
Docker Compose.

Moving an existing Coolify server to coolify-rs is a different procedure: see [MIGRATING.md](MIGRATING.md).

## Requirements

- A clean server with at least 2 CPU cores, 2 GB of memory and 30 GB of disk.
- amd64 or arm64. Ubuntu LTS is tested. Like Coolify's installer, the script also handles Debian, the RHEL family,
  SUSE, Arch and Alpine.
- Root access, and ports 22 (SSH), 80 and 443 (the proxy) and 8000 (the dashboard) reachable.

## Install

```bash
curl -fsSL https://github.com/devsolux/coolify/releases/latest/download/install.sh | sudo bash
```

This installs the newest release. The installer reads the release's version once, then downloads the files of that
release's own tag and checks them against its `SHA256SUMS` before it puts anything in place. To install a particular
release, take the installer from its tag and pass its version:

```bash
curl -fsSL https://github.com/devsolux/coolify/releases/download/v1.0.1/install.sh | sudo bash -s 1.0.1
```

The releases and the image are public: no GitHub account or token is needed.

When the script finishes, open `http://<your-server>:8000` and register. The first account owns the instance.
Registration stays open for 10 minutes after each start; `docker restart coolify` opens it again. Then add a server,
create a project and deploy.

**Back up `/data/coolify/source/.env` somewhere safe.** It holds the `APP_KEY` that encrypts your secrets. Without it,
the database cannot be read. Running the installer again keeps the secrets, the key and the data.

### Check the files before running them

Each release has a `SHA256SUMS` file next to the installer files. To read the script before running it:

```bash
V=1.0.1
curl -fsSLO "https://github.com/devsolux/coolify/releases/download/v$V/install.sh"
curl -fsSLO "https://github.com/devsolux/coolify/releases/download/v$V/SHA256SUMS"
sha256sum --check --ignore-missing SHA256SUMS
less install.sh
sudo bash install.sh "$V"
```

### Installer settings

Set these in the environment of `bash`, for example `curl ... | sudo AUTOUPDATE=false bash`.

| Variable | Meaning |
|---|---|
| `COOLIFY_RS_CDN` | Where releases come from. Default: the GitHub releases of devsolux/coolify. Any other address is a mirror: a folder with the files of one release and their `SHA256SUMS`, as `scripts/release-assets.sh` writes them. Kept for later upgrades |
| `COOLIFY_RS_REGISTRY`, `COOLIFY_RS_IMAGE` | Registry and name of the coolify-rs image. Default `ghcr.io` and `devsolux/coolify-rs`. Kept for later upgrades |
| `COOLIFY_RS_IMAGE_FILE` | Load the image from a `docker save` file instead of pulling it. Implies `COOLIFY_RS_PULL=false` |
| `COOLIFY_RS_PULL=false` | Use the image already on the server, now and on later upgrades. Set it back to `true` in `.env` to pull releases again |
| `REGISTRY_URL` | Registry of Coolify's helper image. Default `docker.io`, as in Coolify |
| `ROOT_USER_EMAIL`, `ROOT_USER_PASSWORD`, `ROOT_USERNAME` | Create the first user during the install |
| `AUTOUPDATE=false` | Turn off automatic updates |
| `DOCKER_ADDRESS_POOL_BASE`, `DOCKER_ADDRESS_POOL_SIZE`, `DOCKER_POOL_FORCE_OVERRIDE` | Docker's address pool, as in Coolify's installer |

## What runs on the server

`/data/coolify/source` holds `.env` and the Compose files: `docker-compose.yml`, `docker-compose.prod.yml` and, if you
add one, `docker-compose.custom.yml`, which is kept on every upgrade. They start three containers on the `coolify`
network:

| Container | Image | What it does |
|---|---|---|
| `coolify` | `ghcr.io/devsolux/coolify-rs:<version>` | The API, the web UI and all background work. Its host name is `coolify` |
| `coolify-db` | `postgres:15-alpine` | The database, in the `coolify-db` volume |
| `coolify-redis` | `redis:7-alpine` | Part of Coolify's layout, so that its volume and a `docker-compose.custom.yml` that changes it stay valid. coolify-rs does not use it |

| Port | Use |
|---|---|
| 8000 on the server (`APP_PORT`) | The dashboard and the API (port 8080 in the container) |
| 6002 in the `coolify` network only | `/terminal/ws`, for the proxy of an instance with a domain. The dashboard's own port serves it too |

| In the `coolify` container | From | Holds |
|---|---|---|
| `/data/coolify-rs/ssh` | `/data/coolify/ssh` | The pinned host keys (`known_hosts`) and ssh's home folder (`home`). Private keys stay in the database: coolify-rs deletes every file in `keys` when it starts, and writes a key there only while a command runs |
| `/data/coolify-rs/images` | `/data/coolify/images` | Avatars and project icons |
| `/data/coolify-rs` | the `coolify-rs-data` volume | The version file, the release found by the last update check (`release.json`), database imports waiting to run, webhook receipts of server transfers |

Each container has a memory ceiling, and Docker keeps at most five 20 MB log files of each, even where `install.sh`
left `/etc/docker/daemon.json` alone (a server with containers running, such as one moved from Coolify):

| Container | Memory limit | Reserved | Also |
|---|---|---|---|
| `coolify` | 2 GB | 256 MB | at most 4096 processes |
| `coolify-db` | 2 GB | 256 MB | 256 MB of `/dev/shm`; a minute to shut down cleanly |
| `coolify-redis` | 512 MB | | |

The limits are set for a server of 4 vCPU and 8 GB, far above normal use, so they only stop a runaway container from
taking the server and its applications down; on a server with less memory they change nothing. The reserved memory is
the last the kernel reclaims when applications fill the server. To change a value, set the same key (`mem_limit`,
`mem_reservation`, `pids_limit`, `shm_size`) for the service in `docker-compose.custom.yml` and recreate the container.
Docker Compose refuses `deploy.resources.limits` beside these keys, and an upgrade then stops before it changes anything.

The `coolify` container runs as uid 9999, with no Linux capabilities and `no-new-privileges`, and its image has no
setuid program. Process 1 is `tini`, which stops coolify-rs cleanly and reaps the processes `ssh` leaves behind. It has
no Docker socket: it manages this server over SSH, like every other server. Besides coolify-rs, the image holds `ssh`,
`curl` and `cloudflared`, the last for servers reached through a Cloudflare tunnel.

## Change a setting

coolify-rs reads its settings (the `COOLIFY_RS_*` variables, `APP_KEY` and the others) from
`/data/coolify/source/.env` when its container is created. `docker restart coolify` keeps the old values. After
editing `.env`, recreate the container, as root:

```bash
cd /data/coolify/source && docker compose --env-file .env -f docker-compose.yml -f docker-compose.prod.yml up -d --no-deps --force-recreate coolify
```

With a `docker-compose.custom.yml`, add `-f docker-compose.custom.yml` after the other two files. Everyone is signed out.
To check a value:

```bash
docker exec coolify printenv COOLIFY_RS_DATABASE_HOSTS
```

### Default limits for services

Coolify starts one-click and Docker Compose services without memory or process limits unless their Compose file sets
them, so one leaking container can take the whole server down. coolify-rs can add a cap to every container that sets
none (ADR 0019). It is off by default; turn it on in `.env`:

| Variable | Default | Meaning |
|---|---|---|
| `COOLIFY_RS_SERVICE_LIMITS` | `off` | `on` turns on the caps and the start log's capacity and architecture lines |
| `COOLIFY_RS_SERVICE_MEMORY_CAP` | `75` | Memory cap of one container, in percent of the server's memory (1 to 100) |
| `COOLIFY_RS_SERVICE_PIDS_CAP` | `4096` | Process cap of one container |
| `COOLIFY_RS_SERVICE_CPU_CAP` | unset | CPU cap of one container, in percent of the server's CPUs (1 to 100); unset means no CPU cap |

A value a service's Compose file sets always wins. The caps apply at each service's next start. The server's size
comes from its details: after resizing a server, refresh them on its page. An invalid value stops coolify-rs at
startup with a message that names the variable.

## Upgrade

Use the Upgrade button in the dashboard, turn on automatic updates in Settings → Updates, or upgrade by hand on the
server. Settings → Updates has two channels:

- **Stable**: the newest published release of devsolux/coolify that is not a draft or a prerelease, found through
  GitHub's API without an account. With `COOLIFY_RS_CDN` set to a mirror, the release in that folder.
- **Custom image**: a tag of `ghcr.io/devsolux/coolify-rs`, such as `pr-1234`. Only an instance admin installs it,
  and only by hand; it is never installed on a schedule.

Each check finds one release and keeps its exact tag. Before anything changes, coolify-rs downloads that release's
`SHA256SUMS`, checks every file of the release against it, and checks that its `versions.json` names the release.
`upgrade.sh` checks the files again on the server. A missing file, a wrong checksum or a source that does not answer
stops the upgrade with a message, and nothing is replaced. An equal or older release is never installed.

With `COOLIFY_RS_PULL=false`, nothing is upgraded on a schedule, and an upgrade started by hand needs the release's
image on the server already. Without `COOLIFY_RS_CDN` (and without the `COOLIFY_RS_VERSIONS_URL` that 1.0.x installs
wrote), updates are off; set it in `/data/coolify/source/.env` and [recreate the container](#change-a-setting).

GitHub lets a server without an account call its API 60 times an hour. The default check runs hourly; when many
servers share one address and GitHub refuses, the check says so, and a mirror avoids GitHub.

To upgrade by hand, take `upgrade.sh` from the release you want, check it, and run it as root. The helper version is in
that release's `versions.json`:

```bash
V=1.0.1
mkdir -p /root/coolify-upgrade-$V && cd /root/coolify-upgrade-$V
for f in SHA256SUMS upgrade.sh versions.json; do curl -fsSLO "https://github.com/devsolux/coolify/releases/download/v$V/$f"; done
sha256sum --check --ignore-missing SHA256SUMS
cp upgrade.sh /data/coolify/source/upgrade.sh
bash /data/coolify/source/upgrade.sh "$V" <helper version>
```

`upgrade.sh` takes the other files from the same release and checks them against its `SHA256SUMS`. It downloads them
to a temporary folder and dumps the database to `/data/coolify/backups/coolify-rs-upgrades/`. Only when both succeed
does it put the files in `/data/coolify/source`; otherwise it stops and the installation stays as it was. A stopped
`coolify-db` container is started for the dump. When the `coolify-db` volume exists but the container does not, the
upgrade stops; `COOLIFY_RS_SKIP_DB_BACKUP=true` (in the environment of `upgrade.sh`) upgrades without a dump. To
restore a dump:

```bash
docker exec -i coolify-db pg_restore -U coolify -d coolify --clean --if-exists < <dump file>
```

Upgrading signs everyone out, because coolify-rs keeps sessions in memory.

## Versions

coolify-rs versions follow [Semantic Versioning](https://semver.org). Each release names the Coolify releases it
takes over in its release notes (`docs/releases/`): coolify-rs 1.0.0 takes over Coolify 4.7.9 and 4.7.10. The
dashboard, What's New, the upgrade checks and `coolify-rs --version` report the coolify-rs version. `GET /api/v1/version` reports
the Coolify version, because API clients compare it with Coolify releases. The database schema is Coolify's, so a
coolify-rs release only works with a database at the Coolify versions it takes over (see [MIGRATING.md](MIGRATING.md)).

Images: `ghcr.io/devsolux/coolify-rs:<version>` and `:latest`, for `linux/amd64` and `linux/arm64`.

## Install from a local build

To try a change before it is released, build the image on a machine with Docker 23 or later (the Dockerfile needs
BuildKit) and this repository. The release build of the Rust binary needs about 8 GB of memory for Docker (Docker
Desktop: Settings, Resources); run nothing else heavy in Docker meanwhile. Give it the name and tag a release would have; the tag must match the version in
`scripts/install/versions.json`:

```bash
VERSION=$(python3 -c "import json; print(json.load(open('scripts/install/versions.json'))['coolify']['v4']['version'])")
docker build -t "ghcr.io/devsolux/coolify-rs:$VERSION" .
docker save "ghcr.io/devsolux/coolify-rs:$VERSION" -o coolify-rs.tar
```

Then write the release files with their `SHA256SUMS`, as a release publishes them:

```bash
scripts/release-assets.sh /tmp/install
```

Copy `coolify-rs.tar` and the `/tmp/install` folder to the server. Then, as root on the server, publish the folder at an
address that both the server and its containers can reach, and run the installer from it. The folder is a mirror: the
installer and later upgrades check its files against its `SHA256SUMS`.

```bash
grep -q host.docker.internal /etc/hosts || echo "127.0.0.1 host.docker.internal" >> /etc/hosts
(cd install && nohup python3 -m http.server 8899 --bind 0.0.0.0 > /tmp/coolify-rs-cdn.log 2>&1 &)
curl -fsSL http://host.docker.internal:8899/install.sh |
  COOLIFY_RS_CDN=http://host.docker.internal:8899 COOLIFY_RS_IMAGE_FILE="$PWD/coolify-rs.tar" bash
```

The image file sets `COOLIFY_RS_PULL=false`, so later upgrades use images already on the server (see
[Installer settings](#installer-settings)).

A throwaway virtual machine (Multipass, OrbStack, UTM or a cloud server) is a good place for a first try.
