# coolify-rs on a server

The runbook for coolify-rs itself: the container image and the Docker Compose install that `install.sh` sets up. How to
install, upgrade and change a setting is in [docs/INSTALL.md](../../docs/INSTALL.md); this page is what is checked
before a release, on the build machine and on a fresh server.

| | |
| --- | --- |
| Repository | `github.com/devsolux/coolify`; its GitHub releases hold the installer files and their `SHA256SUMS` (`COOLIFY_RS_CDN`, ADR 0020) |
| Image | `ghcr.io/devsolux/coolify-rs:<version>` and `:latest`, `linux/amd64` and `linux/arm64` ([`Dockerfile`](../../Dockerfile)) |
| Compose files | [`scripts/install/docker-compose.yml`](../../scripts/install/docker-compose.yml) and [`docker-compose.prod.yml`](../../scripts/install/docker-compose.prod.yml) |
| Server | Ubuntu LTS, 2 vCPU, 2 GB RAM, 30 GB disk at least; a throwaway VM for the checks |
| Production reference | A Zenyx Cloud 8: 4 vCPU, 8 GB RAM, 150 GB disk, Ubuntu 24.04 LTS. The Compose limits are set for this size ([Sizing](#sizing)) |

## Sizing

[`docker-compose.prod.yml`](../../scripts/install/docker-compose.prod.yml) gives each container a ceiling for a server
the size of a Zenyx Cloud 8 (the kernel reports about 7923 MiB), the same model as the
[database host reference](../zenyx-cloud-8/README.md). coolify-rs runs on its own server, never on a database host.

| Container | Memory limit | Reserved | Also |
| --- | ---: | ---: | --- |
| `coolify` | 2048 MiB | 256 MiB | 4096 processes |
| `coolify-db` | 2048 MiB | 256 MiB | `shm_size` 256 MiB, `stop_grace_period` 1 minute |
| `coolify-redis` | 512 MiB | | |

- **Memory.** The benchmark ([compat/bench/RESULTS.md](../../compat/bench/RESULTS.md)) measured coolify-rs at 30 MiB
  idle and 165 MiB at its peak under load, and PostgreSQL at 118 MiB idle. The limits are ceilings for a runaway
  container, not budgets: together at most 4608 MiB, and the 512 MiB reserved (`memory.low`) is the last the kernel
  reclaims. The rest of the server is for the applications and
  the proxy; with `COOLIFY_RS_SERVICE_LIMITS=on` each service container is capped at 75% of it (ADR 0019).
- **CPU.** No CPU limit: coolify-rs works in short bursts, and a cap would slow the dashboard rather than protect the
  applications. Builds run in Docker on the server, outside these containers.
- **Disk.** The three containers' logs take at most 300 MB (five 20 MB files each). The rest of the 150 GB is for the
  applications' images and builds, `/data/coolify/backups`, and the database volume.
- **Smaller servers.** A limit at or above the server's memory does nothing, so the same file serves the 2 GB minimum.

## 1. What the image holds

| Path | What |
| --- | --- |
| `/usr/local/bin/coolify-rs` | The server. `serve` (default), `boot` (what the install runs), `healthcheck`, `check-schema`, `check-portable` |
| `/usr/share/coolify-rs/ui` | The web UI (`COOLIFY_RS_UI_DIR`) |
| `/usr/share/coolify-rs/templates` | Coolify's service templates (`COOLIFY_RS_TEMPLATES_DIR`) |
| `/usr/share/coolify-rs/dbhost` | The database host agent for x86_64 and aarch64, with `SHA256SUMS` (`COOLIFY_RS_DBHOST_AGENTS`) |
| `/usr/local/bin/cloudflared` | The SSH ProxyCommand for servers behind a Cloudflare tunnel; the version Coolify's image ships |
| `/data/coolify-rs` | The data folder (`COOLIFY_RS_DATA_DIR`), uid and gid 9999, mode 0700 |

It runs as `9999:9999`, `tini` is process 1, and it has no setuid or setgid program. The health check is
`coolify-rs healthcheck`: `GET /api/health` on the listening port, 200 within two seconds.

## 2. Build checks

On the machine that builds the release, from the repository, with about 8 GB of memory for Docker and nothing else
heavy running in it (the test suite's databases included):

```bash
make image
```

```bash
make trivy-image
```

```bash
docker run --rm --entrypoint sh coolify-rs:local -c 'id; cloudflared --version; cd /usr/share/coolify-rs/dbhost && sha256sum -c SHA256SUMS'
```

```bash
docker run --rm --user 0:0 --entrypoint find coolify-rs:local / -xdev -perm /6000 -type f
```

- [ ] `make trivy-image` reports nothing.
- [ ] `id` prints `uid=9999(coolify-rs) gid=9999(coolify-rs) groups=9999(coolify-rs)`; `cloudflared` answers with its
      version; both agent builds are `OK`.
- [ ] The search for setuid and setgid programs prints nothing. It runs as root: as uid 9999 it cannot read `/root`,
      `/etc/ssl/private` or `/var/cache`, and would miss a program there.
- [ ] Both architectures build: `make image PLATFORM=linux/amd64` on an arm64 machine, or the other way round.

The release workflow runs these checks, except trivy, on each platform's image as pushed, together with its
architecture, `coolify-rs --version` and `tini` as process 1, and tags no image that fails one.

The build context is an allowlist ([`.dockerignore`](../../.dockerignore)). A new file the build needs goes into it and
into the `Dockerfile` together; nothing else, and never a key or an `.env` file, reaches the builder.

## 3. A fresh install

On a throwaway VM, with the image built above ([Install from a local build](../../docs/INSTALL.md#install-from-a-local-build)),
or with the published release.

- [ ] With the published release, the install command of [docs/INSTALL.md](../../docs/INSTALL.md#install) works on a
      server with no GitHub sign-in: the repository `devsolux/coolify` and the `coolify-rs` package in GitHub's
      container registry are public. While either is private, the downloads answer 404.
- [ ] The installer ends with "coolify-rs is ready!" and the dashboard opens on port 8000.
- [ ] The container is set up as the Compose files say:

  ```bash
  docker inspect coolify --format '{{.Config.Hostname}} {{.Config.User}} {{.HostConfig.CapDrop}} {{.HostConfig.SecurityOpt}} {{.State.Health.Status}}'
  ```

  prints `coolify 9999:9999 [ALL] [no-new-privileges:true] healthy`.
- [ ] Process 1 is `tini`, and the data folder is the volume:

  ```bash
  docker exec coolify sh -c 'cat /proc/1/comm; stat -c "%u:%g %a" /data/coolify-rs'
  ```

  prints `tini` and `9999:9999 700`.
- [ ] The limits and log rotation of [Sizing](#sizing) are applied:

  ```bash
  docker inspect coolify coolify-db coolify-redis --format '{{.Name}} {{.HostConfig.Memory}} {{.HostConfig.MemoryReservation}} {{.HostConfig.ShmSize}} {{.HostConfig.LogConfig.Config}}'
  ```

  prints `/coolify 2147483648 268435456 67108864`, `/coolify-db 2147483648 268435456 268435456` and
  `/coolify-redis 536870912 0 67108864`, each followed by `map[max-file:5 max-size:20m]`.
- [ ] Only the dashboard is published: `docker port coolify` lists `8080/tcp -> 0.0.0.0:8000` (and `[::]:8000`), and
      `docker port coolify-db` and `docker port coolify-redis` list nothing.
- [ ] `docker exec coolify coolify-rs check-schema` shows `"read_only_reason": null`.
- [ ] The server `localhost` validates, and a deployment of a small application succeeds.

## 4. Upgrade and restart

- [ ] **Upgrade.** Upgrade to a newer build from the dashboard. The container is replaced, the `coolify-rs-data`
      volume and `/data/coolify/ssh` are kept, and `/data/coolify/backups/coolify-rs-upgrades/` has a new dump.
- [ ] **An interrupted deployment.** Start a deployment that takes a minute, then recreate the container while it runs
      ([Change a setting](../../docs/INSTALL.md#change-a-setting)). When coolify-rs is back, the deployment is failed
      at once, not left "in progress".
- [ ] **A setting.** Add `COOLIFY_RS_DATABASE_HOSTS=on` to `.env`, recreate the container, and check that the main
      menu shows Database Hosts.
- [ ] **Stop.** `docker stop coolify` returns within a few seconds, and `docker logs coolify` ends with
      "shutdown signal received".

## 5. From Coolify and back

`compat/diff/install/migrate.py` runs [docs/MIGRATING.md](../../docs/MIGRATING.md) on a throwaway OrbStack VM: Coolify
4.7.10, the dry run, the move to coolify-rs, a deployment, and the way back.

- [ ] Every check of `migrate.py` passes.
- [ ] After going back, `docker volume rm coolify-rs-data` removes the volume coolify-rs added. The files it also leaves
      (`/data/coolify/ssh/known_hosts` and `ssh/home`, `/data/coolify/backups/coolify-rs-upgrades/`, the
      `upgrade-<date>.log` files and the `COOLIFY_RS_*` lines in `.env`) are listed in
      [docs/MIGRATING.md](../../docs/MIGRATING.md); Coolify does not read them.
