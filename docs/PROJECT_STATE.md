# Project State

Verify these claims against the repository before relying on them.

## Release

| | |
|---|---|
| Version | `1.0.1` (`Cargo.toml`, `[workspace.package]`), released on 2026-12-09: tag `v1.0.1` on commit `8242d56`, the [GitHub release](https://github.com/devsolux/coolify/releases/tag/v1.0.1) (the latest), notes in [releases/v1.0.1.md](releases/v1.0.1.md) and [CHANGELOG.md](../CHANGELOG.md). `1.0.0` (tag `v1.0.0` on `2100099`, released the same day) trusts only the registry key `coolify-rs-registry-2026`, whose secret half was lost, so it cannot verify any registry index ([ADR 0015](decisions/0015-plugin-registry-in-this-repository.md), amendment) |
| Implements | Coolify 4.7.10, tag `v4.7.10` @ `f55221789d0f39a1157de2e4728b5538cb916d33` (`coolify_domain::version::COOLIFY_VERSION`) |
| Takes over | the databases of Coolify 4.7.9 (`v4.7.9` @ `fb4bf6a3671e423e02e93591cd339b80f008d4f3`) and 4.7.10, whose schema and migrations are the same (`TAKES_OVER`) |
| Schema baseline | `compat/baseline/upstream-4.7.9-*.sql`; `bootstrap::MIGRATIONS` is empty. A database from a Coolify older than 4.7.9 is refused at startup and left unchanged |
| Upstream analysed up to | `f55221789…`, v4.7.10 (`migration/state.json`: `last_analyzed`; run `run-fb4bf6a36-f55221789`) |
| Upstream integrated up to | `fb4bf6a3…`, v4.7.9 (`last_integrated`); `coolify-port mark-integrated --run-id run-fb4bf6a36-f55221789` records the 4.7.10 port once it is merged |
| Toolchain | Rust 1.100.1, MSRV 1.100 (`rust-toolchain.toml`); Node.js 24 or newer for the web UI (`.nvmrc`, `engines`) |
| Image | `ghcr.io/devsolux/coolify-rs:<version>`, amd64 and arm64, built from `Dockerfile` (Debian 12, uid 9999, `tini`, `cloudflared` 2026.11.2). `1.0.1` and `latest` were published by the release workflow on 2026-12-09 (run `48422013255`), index digest `sha256:4888a1a698fcbe16e44e33bf3d7331c81f1f94d7f06bdb922a3b427b7059be06`; `1.0.0` (run `48336760261`, `sha256:cc34dbbb282cf076598f608993d89e2e2782a9e8ef95a499c2b585bc64828570`) stays published. The workflow's image checks passed on both platforms in both runs: architecture, version, uid 9999, `tini` as process 1, no setuid or setgid programs, the agents' `SHA256SUMS`, `cloudflared`. The package is private, like the repository |
| Repository | `github.com/devsolux/coolify`: private. Releases `v1.0.0` and `v1.0.1` hold the installer files and their `SHA256SUMS`. `registry/dist` was published on 2026-12-09 (registry run `48420696687`, commit `0028d76`): an index with no plugins, signed with `coolify-rs-registry-2026-12`. The install command, `upgrade.sh`, the image and the plugin registry's default address answer 404 to anyone signed out until the repository and the `coolify-rs` package are public. Until then, [install from a local build](INSTALL.md#install-from-a-local-build), and serve `registry/dist` at an address the instance can reach, set in `COOLIFY_RS_PLUGIN_REGISTRY_URL` ([PLUGINS.md](PLUGINS.md#settings)) |

## Where things are documented

- What is ported, and how it was verified: [FEATURE_INVENTORY.md](FEATURE_INVENTORY.md).
- Where coolify-rs differs from Coolify: [KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md).
- Contracts: [API_COMPATIBILITY.md](API_COMPATIBILITY.md), [DATABASE_COMPATIBILITY.md](DATABASE_COMPATIBILITY.md),
  [SECURITY_MODEL.md](SECURITY_MODEL.md).
- Upstream versions and captured artifacts: [UPSTREAM_BASELINE.md](UPSTREAM_BASELINE.md).
- Architectural decisions: ADRs 0001–0021 in [decisions/](decisions/) (0017 is proposed).
- The product's name in the UI, What's New from `CHANGELOG.md`, the removed Feedback and sponsorship, and updates
  from this repository's checked releases (Stable and Custom image): ADR 0020, not yet released (`[Unreleased]` in
  [CHANGELOG.md](../CHANGELOG.md)).
- Default limits and capacity warnings for services (coolify-rs's own, off unless `COOLIFY_RS_SERVICE_LIMITS=on`):
  ADR 0019, the settings in [INSTALL.md](INSTALL.md#default-limits-for-services).
- Database hosts (coolify-rs's own, behind a flag until the check on a real server):
  [DATABASE_HOSTS.md](DATABASE_HOSTS.md); the server runbooks are in [deploy/](../deploy/README.md). A host is a
  dedicated server (ADR 0016) or, not yet released, the server coolify-rs runs on, shared with it (ADR 0021).
- The container image and the Docker Compose install: [INSTALL.md](INSTALL.md#what-runs-on-the-server), and the
  release checks in [deploy/coolify-rs/](../deploy/coolify-rs/README.md).
- What changed in each release: [releases/](releases/).
- Upstream migration runs: `migration/ledger/`.

## Evidence (reproduce)

```bash
docker compose up -d --wait && ./scripts/testing-host-up.sh
COOLIFY_RS_TEST_SSH=127.0.0.1:2223 COOLIFY_RS_TEST_SSH_KEY=compat/testing-host/secrets/id_ed25519 ./scripts/test.sh
(cd frontend && npm ci && npm run check && npm run build)   # UI type check and build
./scripts/reference-up.sh && ./scripts/reference-seed.sh    # official coollabsio/coolify:4.7.10 on 127.0.0.1:18000
python3 compat/diff/differential.py --tokens compat/reference/secrets/tokens.json
./scripts/verify-encrypter-interop.sh
```

Each script in `compat/diff/` says at the top what it needs and compares.

## Open decisions

1. Enabling an AI repair agent (`port.toml`, `[repair].agent_command`) is a security decision
   (see [SECURITY_MODEL.md](SECURITY_MODEL.md)).
2. Database hosts still need a check on a real server: an Ubuntu 24.04 host, run by systemd, where the server check
   installs the agent, the setup hardens the server and starts MySQL, PostgreSQL and the projects' Redis, a project's
   self-test passes on each engine, the lockout guard puts back a change that shuts coolify-rs out, the backup timers
   fire, a backup reaches S3, a lost host is recovered onto a new server from S3, and a removed host's databases
   still answer. The agent lab (`compat/dbhost/lab`, Docker-in-Docker with real Docker, MySQL 8.4, PostgreSQL 18 and
   Redis 8) passed on 2026-12-03, with backups to the server, the check, every kind of restore (to a point in time on
   both engines, beside and in place, the undo, the whole PostgreSQL server), export and import, the health checks
   with alerts to an https receiver, the maintenance window's guarded restart and cleanup, the recovery of a second
   server from a copy of the backup directory, `coolify-dbhost status`, a removal after which the databases still
   answered, and two attacks of a project on the server that fail: a `search_path` set to hand its functions to the
   agent's superuser, and imported dumps with root as definer or a `BINLOG` statement. It stubs systemd, ufw and
   journald, so the timers and `OnFailure=` alerts are checked on a real server. The SSH lab
   (`compat/dbhost/lab/ssh`, an Ubuntu 24.04 server in a container that coolify-rs reaches as root over SSH) passed on
   2026-12-03 through coolify-rs itself (`COOLIFY_RS_TEST_DBHOST=1`): adding and validating the server with its host
   key pinned, the check and the setup from scratch, a project with every engine and its self-tests, a backup, MySQL
   restores to a point in time and from the backup, export and import, a setting, an agent update, and a PostgreSQL
   point-in-time restore during which coolify-rs was restarted, after which the new coolify-rs followed the task to
   its end. It also stubs systemd, so it leaves the same checks to a real server. The steps for that server are the
   [Zenyx Cloud 8 runbook](../deploy/zenyx-cloud-8/README.md), sections 4 and 6, with its read-only host check
   (`verify-host.sh`).
3. `cargo audit` flags chrono and chrono-tz as unmaintained (RUSTSEC-2026-0543, RUSTSEC-2026-0555).
   [ADR 0017](decisions/0017-dates-and-times-on-jiff.md) (proposed) moves dates and times to jiff with jiff-sqlx,
   behind a crate of our own. Its first step is still open: checking PHP's time zone data on the reference instance.

## Local environment notes

- Upstream mirror: `.upstream/coolify.git` (bare; `git fetch --deepen=N` for more history).
- Reference stack: `docker compose -f compat/reference/compose.yaml down -v` removes it.
- Dev Postgres: `docker compose down` (data on tmpfs).
- Test logins for the reference instance: `compat/reference/secrets/ui-login.txt` (git-ignored, throwaway).
