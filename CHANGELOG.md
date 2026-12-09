# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Each release also names the Coolify releases whose databases it takes over. The full notes of each release, with
upgrade instructions, are in [docs/releases/](docs/releases/); where coolify-rs and Coolify still differ is in
[docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md).

## [Unreleased]

## [1.0.1] - 2026-12-09

Takes over Coolify 4.7.9 and 4.7.10, like 1.0.0, and behaves like Coolify 4.7.10. [Release notes](docs/releases/v1.0.1.md).

### Security

- The plugin registry trusts a new signing key, `coolify-rs-registry-2026-12`, instead of `coolify-rs-registry-2026`.
  The secret half of the old key was lost before it signed an index, so 1.0.0 cannot verify any registry index, and
  whoever finds that secret half later cannot sign one for 1.0.1 ([ADR 0015](docs/decisions/0015-plugin-registry-in-this-repository.md)).

## [1.0.0] - 2026-12-09

The first release. It takes over Coolify 4.7.9 and 4.7.10, which share one database schema, and behaves like Coolify
4.7.10. `GET /api/v1/version` reports `4.7.10`; the dashboard, `coolify-rs --version` and the image tag report `1.0.0`.
[Release notes](docs/releases/v1.0.0.md).

### Added

- Coolify's REST API (`/api/v1`) with upstream's status codes, messages and response bytes: tokens, teams, projects,
  environments, servers, applications, databases, services, deployments, backups, notifications and cloud providers.
- The web UI, ported from Coolify's markup and stylesheet, with coolify-rs's own name and logo.
- Deployments for every build pack (Dockerfile, Docker Compose, Docker image, static, Nixpacks and Railpack), with
  preview deployments, rollbacks, additional servers, build servers, registries and Swarm.
- Server management over SSH with pinned host keys: validation, Traefik and Caddy proxies, Sentinel metrics, Docker
  cleanup, the terminal, server transfers and patch checks.
- Standalone databases (PostgreSQL, MySQL, MariaDB, MongoDB, Redis, KeyDB, Dragonfly and ClickHouse) with S3 backups
  and imports, and one-click services from Coolify's template catalogue.
- The scheduler: scheduled tasks, backups and Coolify's instance jobs.
- Git sources (GitHub Apps, GitLab, Gitea, Bitbucket and deploy keys), secret managers, managed DNS, Cloudflare Tunnels,
  notifications and GitHub runners.
- Taking over a Coolify 4.7.9 or 4.7.10 server in place, with its database, secrets, SSH keys and running resources,
  and handing the database back to Coolify ([MIGRATING.md](docs/MIGRATING.md)).
- An installer and upgrader modelled on Coolify's. The image `ghcr.io/devsolux/coolify-rs` is built for amd64 and arm64.
  It runs as uid 9999 with no Linux capabilities, `tini` as process 1 and no setuid program. The `coolify`,
  `coolify-db` and `coolify-redis` containers have memory limits and rotated logs.
- WebAssembly plugins on the `coolify-rs:plugin@1.0.0` interface, and a plugin registry with a signed index
  ([PLUGINS.md](docs/PLUGINS.md)).
- Database hosts, behind `COOLIFY_RS_DATABASE_HOSTS=on`. coolify-rs turns a dedicated server into a host for MySQL 8.4,
  PostgreSQL 18 and Redis, with TLS, encrypted backups on the server and in S3, point-in-time restores, health checks
  and alerts, maintenance windows, recovery onto a new server and removal ([DATABASE_HOSTS.md](docs/DATABASE_HOSTS.md),
  ADR 0016). Coolify has no counterpart.
- Default limits for services, behind `COOLIFY_RS_SERVICE_LIMITS=on`. Every service container that sets no memory or
  process limit gets a cap, and the start log shows the server's memory use and warns about an architecture mismatch
  (ADR 0019). Coolify has no counterpart.

### Security

- Remote commands are built without shell interpolation, secrets are never logged, and every query is scoped to the
  team.
- SSH host keys are pinned, and a changed key is refused by default (`SSH_HOST_KEY_CHECKING=enforce`; Coolify's
  default is `warn`).
- Every deliberate difference from Coolify made for security is listed in
  [docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md).

[unreleased]: https://github.com/devsolux/coolify/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/devsolux/coolify/releases/tag/v1.0.0
