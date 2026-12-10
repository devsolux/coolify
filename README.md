<p align="center">
  <img src="frontend/public/coolify-rs-logo.svg" alt="coolify-rs logo" width="120" height="120">
</p>

<h1 align="center">Coolify but FULLY in Rust</h1>

<p align="center">
  <strong>Coolify's API, database and interface in one Rust binary.</strong><br>
  It idles in 30 MB and serves the API up to 9× faster.
</p>

<p align="center">
  <a href="CHANGELOG.md"><img alt="Release 1.1.0" src="https://img.shields.io/badge/release-1.1.0-blue"></a>
  <a href="docs/MIGRATING.md"><img alt="Takes over Coolify 4.7.9 and 4.7.10" src="https://img.shields.io/badge/takes%20over-Coolify%204.7.9%20%7C%204.7.10-8c52ff"></a>
  <a href="rust-toolchain.toml"><img alt="Rust 1.100 or newer" src="https://img.shields.io/badge/rust-1.100%2B-orange"></a>
  <a href="docs/INSTALL.md"><img alt="Image for amd64 and arm64" src="https://img.shields.io/badge/image-amd64%20%7C%20arm64-2496ed"></a>
  <a href="LICENSE"><img alt="License Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-green"></a>
</p>

coolify-rs is [Coolify](https://github.com/coollabsio/coolify), the open-source, self-hostable platform for deploying
applications, databases and services to your own servers, rewritten fully in Rust. There is no PHP, no Laravel and no
Horizon left: the API, the web interface's backend, the job runner and the scheduler are one compiled binary.

What you see and what your servers see stay the same. coolify-rs serves Coolify's REST API, reads and writes Coolify's
PostgreSQL database, encrypts secrets the way Coolify does, runs the same commands on your servers and shows the same
interface. You can switch an existing Coolify instance to it and back.

> coolify-rs is an independent project. It is not affiliated with or endorsed by coolLabs, the makers of Coolify.

## Contents

- [Highlights](#highlights)
- [Performance](#performance)
- [Features](#features)
- [Getting started](#getting-started)
- [Documentation](#documentation)
- [Development](#development)
- [Versioning and releases](#versioning-and-releases)
- [Contributing and security](#contributing-and-security)
- [Acknowledgements](#acknowledgements)
- [License](#license)

## Highlights

- **One process, small footprint.** The API, web UI, job runner and scheduler share one binary that idles in about
  30 MB, which helps on the small servers many people self-host on.
- **Safety by construction.** Remote commands are built without shell interpolation, secrets never reach the logs,
  every query is scoped to the team, and SSH host keys are pinned. Where coolify-rs deliberately differs from Coolify
  for security, the difference is documented, never silent.
- **Compatibility you can check.** "Identical" is tested, not assumed. Differential scripts run the same requests,
  deployments and screens against an official Coolify image and coolify-rs side by side, and compare responses,
  database rows, commands on the server and screenshots.
- **No lock-in in either direction.** coolify-rs takes over an existing Coolify database, and Coolify can take a
  coolify-rs database back at the same version.

## Performance

On a server the size of a small VPS, coolify-rs uses a twelfth of the memory, needs a twentieth of the CPU per
request and serves 6–9× more API requests:

| | Coolify | coolify-rs | |
|---|---|---|---|
| Memory at idle | 372 MiB | 30 MiB | 12× less |
| CPU per API request | 11–12 ms | 0.5 ms | 23× less |
| API requests per second, 10 clients | 165–178 | 1,155–1,430 | 6–9× more |
| Listing 113 applications (1.7 MB), 10 clients | 18 req/s | 124 req/s | 7× more |
| Median API response, 1 client | 10–11 ms | 1.2–1.3 ms | 8–9× faster |
| Startup | 1.62 s | 0.22 s | 7× faster |

Both ran as isolated stacks on 2 CPU cores, each with its own PostgreSQL and the same data, with their schedulers
running. Coolify's memory includes Redis. PostgreSQL itself uses a little more memory with coolify-rs (118 against
83 MiB), because its connection pool keeps more connections open. The setup, every endpoint at 1, 10 and 50 clients,
and how to rerun it are in [compat/bench/RESULTS.md](compat/bench/RESULTS.md).

## Features

Everything below runs in the one binary. How each area was ported and verified is in
[docs/FEATURE_INVENTORY.md](docs/FEATURE_INVENTORY.md); where coolify-rs still differs from Coolify,
[docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md) says so.

### From Coolify

**Applications and deployments**

- Every build pack: Nixpacks, Railpack, Dockerfile, Docker Compose, Docker image and static sites.
- Git push deploys through webhooks, manual deploys, redeploys and restarts, with a deployment queue, live build logs
  and cancellation.
- Preview deployments for pull requests, also from forks, whose credentials reach only their own repository.
- Rollbacks, additional servers per application, dedicated build servers, pushes to container registries and Docker
  Swarm stacks.
- Private repositories through GitHub Apps, deploy keys and tokens.
- Domains with Traefik or Caddy labels and automatic TLS certificates (ACME), www redirects and custom labels.
- Environment variables and shared variables per team, project, environment and server, build-time and runtime,
  with secret managers.
- Persistent storage, file storages, volume backups, health checks, resource limits, tags, webhooks, GPUs and
  maintenance mode.
- Clone and move resources between projects, environments and servers, clone whole environments, and Danger Zone
  operations.
- Scheduled tasks for applications and services, with their run history.

**One-click services**

- Coolify's template catalogue, byte for byte the bundle of the release coolify-rs takes over, with its logos.
- Compose editing, per-service settings, status polling, and the public port of a service's database.

**Databases**

- PostgreSQL, MySQL, MariaDB, MongoDB, Redis, KeyDB, Dragonfly and ClickHouse.
- Scheduled backups to S3, SFTP, FTPS and WebDAV storages (through rclone), with retention, restores and imports.
- Public ports, custom configuration, and flushing all data.

**Servers**

- Remote execution over OpenSSH, with SSH host keys pinned and private keys only in short-lived files.
- Server validation and setup, Traefik and Caddy proxies with their dynamic configuration files, Docker cleanup and
  patch checks.
- Sentinel metrics, fleet metrics, resource and dashboard charts, and traffic analytics.
- A browser terminal into servers and containers.
- Server transfers from one instance to another, with a checklist to finish them.
- Cloud providers (Hetzner, DigitalOcean, Vultr, Hostinger) with cloud-init, Cloudflare Tunnels, managed DNS and
  GitHub runners.
- Image scanning of the images resources run, with scan rules for every team.

**Teams, sign-in and access**

- Teams, invitations and roles, and scoped access grants for members and API tokens.
- Sign-in with passwords, two-factor authentication, passkeys and OAuth or SSO providers, with email verification and
  password resets.
- API tokens with abilities and scopes, pausing, rolling and expiry warnings, and an IP allowlist for the API.

**Notifications**

- Email (SMTP and Resend), Discord, Slack, Telegram, Pushover and webhooks, per event, with delivery failures
  recorded.

**REST API**

- All 321 operations of Coolify's `/api/v1`, with Coolify's responses, status codes, errors and byte-for-byte JSON.
- Coolify's API tokens (Sanctum), the API's on and off switch, and the switch of Coolify's MCP server.

**Web interface**

- A port of Coolify's interface: the same pages, layout, markup and stylesheet, in light and dark.
- The dashboard, projects, environments, canvases and project icons, global search, onboarding and the support form.
- The browser title and the brand show the instance's name, or "Coolify" when it has none.
- What's New shows this project's release notes, built into the binary, so it works offline.

**Instance**

- Instance settings, email, OAuth, backups of the instance's own database, and advanced settings.
- The installer and upgrader, with automatic updates on a schedule: the Stable channel installs the newest release of
  this repository, the Custom image channel a tag an admin chooses. Every file is checked against the release's
  `SHA256SUMS` first.
- The scheduler: scheduled tasks, backups and Coolify's instance jobs, in one process without Redis or Horizon.

### Only in coolify-rs

These are off by default, so an instance behaves like Coolify until you turn them on.

- **Database hosts** (`COOLIFY_RS_DATABASE_HOSTS=on`): a dedicated server becomes a managed host for MySQL 8.4,
  PostgreSQL 18 (with pgBackRest and pgvector) and Redis.
  - Setup in five steps, with a server check, server hardening, a firewall and TLS for every engine.
  - Projects with their own databases, users and passwords, self-tests and connection details.
  - Encrypted backups (restic) on the server and in S3, point-in-time restores, exports and imports.
  - Health checks with alerts, a maintenance window, and recovery onto a new server.
  - See [docs/DATABASE_HOSTS.md](docs/DATABASE_HOSTS.md).
- **Default limits for services** (`COOLIFY_RS_SERVICE_LIMITS=on`): every service container that sets no memory or
  process limit gets a cap, the start log shows how full the server is, and templates for one architecture warn on
  the other. See [docs/INSTALL.md](docs/INSTALL.md#default-limits-for-services).
- **WebAssembly plugins:** a sandboxed plugin host (wasmtime) with capabilities that the team approves, panels in the
  web interface, and a registry with a signed index. The first-party plugins are:
  - `alerts`: ntfy, Google Chat, PagerDuty and Opsgenie alerts.
  - `healthchecks`: Healthchecks.io pings for scheduled tasks and backups.
  - `deploy-chains`: deploys of dependent applications.
  - `delivery-metrics`: DORA metrics with CSV exports.
  - See [docs/PLUGINS.md](docs/PLUGINS.md).
- **Takeover and rollback:** coolify-rs takes over a Coolify database in place, and Coolify can take it back at the
  same version. See [docs/MIGRATING.md](docs/MIGRATING.md).
- **An upstream migration engine** (`coolify-port`): it tracks Coolify's repository, classifies each change and plans
  how to port it.

## Getting started

### Requirements

- A clean server with at least 2 CPU cores, 2 GB of memory and 30 GB of disk, amd64 or arm64. Ubuntu LTS is tested.
  For production, a server with 4 vCPU, 8 GB and 150 GB is the reference ([sizing](deploy/coolify-rs/README.md#sizing)).
- Root access, and ports 22, 80, 443 and 8000 reachable.

### Install on a server

As root:

```bash
curl -fsSL https://github.com/devsolux/coolify/releases/latest/download/install.sh | sudo bash
```

Then open `http://<your-server>:8000` and register; the first account owns the instance. Back up
`/data/coolify/source/.env`: it holds the `APP_KEY` that encrypts your secrets. Installer settings, upgrades and
changing a setting are in [docs/INSTALL.md](docs/INSTALL.md).

The installer resolves the latest release once and installs exactly that tag. It checks every file against the
release's `SHA256SUMS` before it puts anything in place. To install without GitHub, from a mirror or a local build,
see [docs/INSTALL.md](docs/INSTALL.md#install-from-a-local-build).

### Move from Coolify

coolify-rs takes over a Coolify server in place, with the same database, secrets, SSH keys and running resources, and
Coolify can take it back. Each release names the Coolify releases it takes over: coolify-rs 1.0.0 takes over Coolify
4.7.9 and 4.7.10. Back up, run the dry-run check, then the same installer: [docs/MIGRATING.md](docs/MIGRATING.md).

### Run it against an existing Coolify database

coolify-rs uses Coolify's schema as it is. Read [docs/DATABASE_COMPATIBILITY.md](docs/DATABASE_COMPATIBILITY.md)
first, and try it on a copy of your database. coolify-rs refuses to start on a database from a Coolify older than
4.7.9, and serves one from a newer Coolify read-only.

```bash
export DATABASE_URL=postgres://coolify:<password>@<host>:5432/coolify
export APP_KEY=<the APP_KEY of that Coolify instance>
cargo run -p coolify-rs -- check-schema
COOLIFY_RS_LISTEN=127.0.0.1:8080 cargo run -p coolify-rs
```

## Documentation

| Topic | Document |
|---|---|
| Installing, upgrading and settings | [docs/INSTALL.md](docs/INSTALL.md) |
| Moving from Coolify and back | [docs/MIGRATING.md](docs/MIGRATING.md) |
| Where coolify-rs differs from Coolify | [docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md) |
| What is ported, and how it was verified | [docs/FEATURE_INVENTORY.md](docs/FEATURE_INVENTORY.md) |
| API and database compatibility | [docs/API_COMPATIBILITY.md](docs/API_COMPATIBILITY.md), [docs/DATABASE_COMPATIBILITY.md](docs/DATABASE_COMPATIBILITY.md) |
| Security model | [docs/SECURITY_MODEL.md](docs/SECURITY_MODEL.md) |
| Database hosts | [docs/DATABASE_HOSTS.md](docs/DATABASE_HOSTS.md) |
| Plugins | [docs/PLUGINS.md](docs/PLUGINS.md) |
| Where the project stands | [docs/PROJECT_STATE.md](docs/PROJECT_STATE.md) |
| Architectural decisions | [docs/decisions/](docs/decisions/) |
| Deployment runbooks and release checks | [deploy/](deploy/README.md) |

## Development

You need Rust (the toolchain in `rust-toolchain.toml`), Node.js 24 or newer (`.nvmrc`), Docker and OpenSSH 7.6 or
newer.

```bash
make setup                                   # the pinned Rust toolchain, the crates and the npm packages
docker compose up -d --wait                  # development PostgreSQL on 127.0.0.1:25432
./scripts/test.sh                            # format check, clippy and every test
(cd frontend && npm ci && npm run build)     # web UI into frontend/dist, which coolify-rs serves
make check                                   # the gate before every push: Rust, plugins and web UI
```

`make help` lists every target. `make clean` removes build output and caches, and the test databases that failed tests
left in the dev Postgres, but keeps the compiled dependencies. `make clean-all` also removes what `make setup` installs,
the Rust target folders, dev instances, test reports, and this repository's Docker containers, volumes and images: the
dev Postgres, the reference instance, the test hosts and the images built or pulled for it. It keeps `.env` files, the
throwaway keys in `*/secrets/`, and everything other projects use in Docker.

For the UI with hot reload, run coolify-rs on `127.0.0.1:18080`, then `cd frontend && npm run dev`. Vite on port
5173 forwards `/ui` and `/api` to it.

### Layout

```
apps/coolify-rs                the server binary: serve, boot, schema and operator commands
apps/coolify-dbhost            the agent coolify-rs installs on a database host
apps/coolify-port              coolify-port, the CLI of the upstream migration engine
crates/coolify-api             HTTP API and web UI routes: middleware, validation, serialization, handlers
crates/coolify-jobs            deployments, server work, the scheduler, notifications, updates, integrations
crates/coolify-remote          SSH execution with pinned host keys and short-lived key files
crates/coolify-db              Coolify's schema, the schema guard and queries
crates/coolify-compat          Laravel and PHP formats: encrypter, Sanctum tokens, json_encode, cron expressions
crates/coolify-domain          types and rules with no I/O: teams, roles, abilities, versions, the product name
crates/coolify-dbhost          database hosts: what coolify-rs and the host agent share, with no I/O
crates/coolify-dbhost-control  database hosts: the agent's transport, task records and guards
crates/coolify-plugins         the WebAssembly plugin host, its interface (wit/) and the registry client
crates/coolify-port            the upstream migration engine: track, classify, map, plan and validate ports
plugins/                       the plugin SDK and first-party plugins (a separate wasm32-wasip2 workspace)
registry/                      the plugin registry: entries and the signed index
frontend/                      the web UI (Svelte 5, TypeScript, Vite, Tailwind)
templates/                     the one-click service templates of the Coolify release coolify-rs takes over
compat/                        baselines, route inventory, mapping registry, differential and screenshot tests
migration/, port.toml          the migration engine's state, ledger and settings
scripts/                       the test gate, reference and test-host scripts, release files
scripts/install/               the installer, the upgrade script and the Compose files a server runs
deploy/                        the image and Compose install checks, and the database host reference servers
docs/                          architecture, compatibility, security model, releases and decisions (docs/decisions)
```

### Configuration

| Variable | Default | Meaning |
|---|---|---|
| `DATABASE_URL`, or `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME`, `DB_PASSWORD` | | PostgreSQL connection |
| `APP_KEY`, `APP_PREVIOUS_KEYS` | | Coolify's encryption key; needed for private keys, secrets and two-factor sign-in |
| `COOLIFY_RS_LISTEN` | `0.0.0.0:8080` | Listen address |
| `COOLIFY_RS_TERMINAL_LISTEN` | `0.0.0.0:6002` | Listen address of the terminal's websocket; `off` turns it off |
| `COOLIFY_RS_UI_DIR` | `frontend/dist` | Built web UI |
| `COOLIFY_RS_DATA_DIR` | `/data/coolify-rs` | Pinned host keys, short-lived key files, the version file, the release found by the last update check and other state |
| `COOLIFY_RS_DB_MAX_CONNECTIONS` | `10` | Connections in the database pool |
| `COOLIFY_RS_SCHEDULER` | on | `off` stops the scheduler, for example when Coolify shares the database |
| `COOLIFY_RS_SECURE_COOKIES` | `false` | `true` marks cookies Secure on every request. Without it they are Secure on requests that reach a trusted proxy over HTTPS |
| `COOLIFY_RS_TRUSTED_PROXIES` | the `coolify` network (set by the installer) | IPs or CIDRs whose `X-Forwarded-*` headers are trusted |
| `SSH_HOST_KEY_CHECKING` | `enforce` | `enforce` refuses a changed host key, `warn` connects and reports it (Coolify's default), `off` checks none |
| `COOLIFY_RS_SSH_MAX_CONCURRENCY` | `32` | Concurrent SSH commands |
| `SSH_COMMAND_TIMEOUT` | `3600` | Seconds, as in Coolify |
| `SESSION_LIFETIME` | `10080` | Minutes |
| `COOLIFY_RS_DATABASE_HOSTS` | off | `on` turns on database hosts |
| `COOLIFY_RS_PLUGINS` | on | `off` turns the plugin system off ([plugin settings](docs/PLUGINS.md#settings)) |
| `COOLIFY_RS_PLUGIN_REGISTRY` | on | `off` stops the daily refresh of the plugin catalogue |
| `COOLIFY_RS_SERVICE_LIMITS` | off | `on` turns on default limits for services ([settings](docs/INSTALL.md#default-limits-for-services)) |
| `COOLIFY_RS_CDN` | the GitHub releases of devsolux/coolify | Where releases come from. Any other address is a mirror: a folder with one release's files and their `SHA256SUMS` |
| `COOLIFY_RS_PULL` | `true` | `false` uses images already on the server and never upgrades on a schedule |
| `COOLIFY_RS_LOG_FORMAT`, `RUST_LOG` | `json` | `pretty` for readable logs, and the log filter |

### Comparing with Coolify

The differential tests run an official Coolify image as the reference and compare it with coolify-rs, request by
request, deployment by deployment and screen by screen:

```bash
git clone --bare --no-single-branch https://github.com/coollabsio/coolify .upstream/coolify.git
./scripts/reference-up.sh                    # official Coolify image on 127.0.0.1:18000, throwaway secrets
./scripts/reference-seed.sh                  # fixture users, teams and tokens through Coolify's own models
scripts/dev-server.sh 18080                  # coolify-rs on 127.0.0.1:18080 against the same database
python3 compat/diff/differential.py --tokens compat/reference/secrets/tokens.json
```

Each script in `compat/diff/` covers one area and says what it needs at the top. The screenshot comparisons are in
`compat/ui/`. [compat/notes/porting-brief.md](compat/notes/porting-brief.md) describes how an area is ported and
when it counts as done.

## Versioning and releases

coolify-rs follows [Semantic Versioning](https://semver.org). It carries two versions:

| Where | Reports |
|---|---|
| Dashboard, What's New, `coolify-rs --version`, image tag | the coolify-rs release, such as `1.1.0` |
| `GET /api/v1/version`, notification footers, server transfer bundles | the Coolify release it takes over, such as `4.7.10` |

API clients and upgrade checks compare the second with Coolify's releases, so it stays a Coolify version. Notable
changes are in [CHANGELOG.md](CHANGELOG.md), and the full notes of each release in [docs/releases/](docs/releases/).
Releases are published by [`.github/workflows/release.yml`](.github/workflows/release.yml): the `ghcr.io/devsolux/coolify-rs`
image for amd64 and arm64, and the installer files with their `SHA256SUMS`. Instances find new releases through
GitHub's API without an account ([ADR 0020](docs/decisions/0020-product-identity-and-own-releases.md)). The web
interface shows the release in the dashboard and in What's New.

## Contributing and security

Contributions are welcome; [CONTRIBUTING.md](CONTRIBUTING.md) explains how, and [AGENTS.md](AGENTS.md) holds the rules
for coding agents. There is no CI on GitHub ([ADR 0018](docs/decisions/0018-ci-runs-locally.md)): `make check` is the gate before every push,
and `make ci` adds the live SSH tests and the image. Report vulnerabilities privately as described in
[SECURITY.md](SECURITY.md).

## Acknowledgements

Coolify shows what self-hosting can feel like. Point it at a server you own, and you get the experience people pay
platforms for: git push deploys, preview deployments, one-click services, managed databases with backups, automatic
TLS, logs, metrics and a terminal. It is open source under Apache-2.0, built in the open and shaped by a large,
friendly community.

coolify-rs exists because of that. Every behaviour here was first designed, built and tested by the Coolify
maintainers and contributors. Thank you, Andras and the whole Coolify community.

## License

Apache-2.0, the same as Coolify. coolify-rs includes files copied or generated from Coolify, which keep their
Apache-2.0 license; see [NOTICE](NOTICE). "Coolify" is a name of coolLabs. coolify-rs uses it to describe what it is
compatible with, and its web interface shows it where Coolify's interface does, so that it can take Coolify's place
([ADR 0020](docs/decisions/0020-product-identity-and-own-releases.md)).
