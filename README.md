<p align="center">
  <img src="frontend/public/coolify-rs-logo.svg" alt="coolify-rs logo" width="120" height="120">
</p>

<h1 align="center">coolify-rs</h1>

<p align="center">
  <strong>Coolify's API, database and interface in one Rust binary.</strong><br>
  It idles in 30 MB and serves the API up to 9× faster.
</p>

<p align="center">
  <a href="CHANGELOG.md"><img alt="Release 1.0.1" src="https://img.shields.io/badge/release-1.0.1-blue"></a>
  <a href="docs/MIGRATING.md"><img alt="Takes over Coolify 4.7.9 and 4.7.10" src="https://img.shields.io/badge/takes%20over-Coolify%204.7.9%20%7C%204.7.10-8c52ff"></a>
  <a href="rust-toolchain.toml"><img alt="Rust 1.100 or newer" src="https://img.shields.io/badge/rust-1.100%2B-orange"></a>
  <a href="docs/INSTALL.md"><img alt="Image for amd64 and arm64" src="https://img.shields.io/badge/image-amd64%20%7C%20arm64-2496ed"></a>
  <a href="LICENSE"><img alt="License Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-green"></a>
</p>

coolify-rs is a Rust implementation of [Coolify](https://github.com/coollabsio/coolify), the open-source, self-hostable
platform for deploying applications, databases and services to your own servers.

It keeps Coolify's behaviour and replaces its foundations. It serves the same REST API, reads and writes the same
PostgreSQL database, encrypts secrets the same way, runs the same commands on your servers and shows the same
interface. Underneath, PHP, Laravel, Horizon and their workers become one compiled Rust service.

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

### From Coolify

- **REST API** (`/api/v1`): tokens, teams, projects, environments, servers, applications, databases, services,
  deployments, backups, notifications, cloud providers and more, with Coolify's responses and errors.
- **Web UI:** a port of Coolify's interface, with the same pages, layout, markup and stylesheet, under coolify-rs's own
  name and logo.
- **Deployments** for every build pack (Dockerfile, Docker Compose, Docker image, static, Nixpacks and Railpack), with
  preview deployments, rollbacks, additional servers, build servers, registries and Swarm.
- **Servers over SSH:** validation, Traefik and Caddy proxies, Sentinel metrics, Docker cleanup, the terminal, server
  transfers and patch checks.
- **Databases:** PostgreSQL, MySQL, MariaDB, MongoDB, Redis, KeyDB, Dragonfly and ClickHouse, with S3 backups and
  imports, and one-click services from Coolify's template catalogue.
- **Scheduler:** scheduled tasks, backups and the instance jobs from Coolify's `Kernel`.
- **Integrations:** Git sources (GitHub Apps, GitLab, Gitea, Bitbucket and deploy keys), secret managers, managed DNS,
  Cloudflare Tunnels, notifications and GitHub runners.
- **Installer and upgrader** modelled on Coolify's own.

### Only in coolify-rs

These are off by default, so an instance behaves like Coolify until you turn them on.

- **Database hosts** (`COOLIFY_RS_DATABASE_HOSTS=on`): a dedicated server becomes a host for MySQL 8.4,
  PostgreSQL 18 and Redis, with TLS, encrypted backups on the server and in S3, point-in-time restores, health checks,
  alerts and recovery onto a new server. See [docs/DATABASE_HOSTS.md](docs/DATABASE_HOSTS.md).
- **Default limits for services** (`COOLIFY_RS_SERVICE_LIMITS=on`): every service container that sets no memory or
  process limit gets a cap, and the start log shows how full the server is. See
  [docs/INSTALL.md](docs/INSTALL.md#default-limits-for-services).
- **WebAssembly plugins:** a sandboxed plugin host and a registry with a signed index. See
  [docs/PLUGINS.md](docs/PLUGINS.md).

Where coolify-rs and Coolify still differ, [docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md) says so.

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

> The repository is private for now, so the installer files and the image need GitHub access. Until it is public,
> [install from a local build](docs/INSTALL.md#install-from-a-local-build).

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

`make help` lists every target. `make clean` removes build output and caches but keeps the compiled dependencies.
`make clean-all` also removes what `make setup` installs, the Rust target folders, dev instances and test reports. It
keeps `.env` files and the throwaway keys in `*/secrets/`.

For the UI with hot reload, run coolify-rs on `127.0.0.1:18080`, then `cd frontend && npm run dev`. Vite on port
5173 forwards `/ui` and `/api` to it.

### Layout

```
apps/coolify-rs         the server binary: serve, boot, schema and operator commands
crates/coolify-api      HTTP API and web UI routes: middleware, validation, serialization, handlers
crates/coolify-jobs     deployments, server work, the scheduler, notifications, integrations
crates/coolify-remote   SSH execution with pinned host keys and short-lived key files
crates/coolify-db       Coolify's schema, the schema guard and queries
crates/coolify-compat   Laravel and PHP formats: encrypter, Sanctum tokens, json_encode, cron expressions
crates/coolify-domain   types and rules with no I/O
crates/coolify-plugins  the WebAssembly plugin host, its interface (wit/) and the registry client
plugins/                the plugin SDK and first-party plugins (a separate wasm32-wasip2 workspace)
registry/               the plugin registry: entries and the signed index
frontend/               the web UI (Svelte 5)
compat/                 baselines, route inventory, mapping registry, differential and screenshot tests
scripts/install/        the installer, the upgrade script and the Compose files a server runs
deploy/                 the image and Compose install checks, and the database host reference servers
docs/                   architecture, compatibility, security model and decisions (docs/decisions)
```

### Configuration

| Variable | Default | Meaning |
|---|---|---|
| `DATABASE_URL`, or `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME`, `DB_PASSWORD` | | PostgreSQL connection |
| `APP_KEY`, `APP_PREVIOUS_KEYS` | | Coolify's encryption key; needed for private keys, secrets and two-factor sign-in |
| `COOLIFY_RS_LISTEN` | `0.0.0.0:8080` | Listen address |
| `COOLIFY_RS_UI_DIR` | `frontend/dist` | Built web UI |
| `COOLIFY_RS_DATA_DIR` | `/data/coolify-rs` | Pinned host keys, short-lived key files, the version file, changelogs and other state |
| `COOLIFY_RS_DB_MAX_CONNECTIONS` | `10` | Connections in the database pool |
| `COOLIFY_RS_SCHEDULER` | on | `off` stops the scheduler, for example when Coolify shares the database |
| `COOLIFY_RS_SECURE_COOKIES` | `false` | `true` marks cookies Secure on every request. Without it they are Secure on requests that reach a trusted proxy over HTTPS |
| `COOLIFY_RS_TRUSTED_PROXIES` | the `coolify` network (set by the installer) | IPs or CIDRs whose `X-Forwarded-*` headers are trusted |
| `SSH_HOST_KEY_CHECKING` | `enforce` | `enforce` refuses a changed host key, `warn` connects and reports it (Coolify's default), `off` checks none |
| `COOLIFY_RS_SSH_MAX_CONCURRENCY` | `32` | Concurrent SSH commands |
| `SSH_COMMAND_TIMEOUT` | `3600` | Seconds, as in Coolify |
| `SESSION_LIFETIME` | `10080` | Minutes |
| `COOLIFY_RS_DATABASE_HOSTS` | off | `on` turns on database hosts |
| `COOLIFY_RS_SERVICE_LIMITS` | off | `on` turns on default limits for services ([settings](docs/INSTALL.md#default-limits-for-services)) |
| `COOLIFY_RS_LOG_FORMAT`, `RUST_LOG` | | `pretty` or `json`, and the log filter |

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
| Dashboard, `coolify-rs --version`, image tag | the coolify-rs release, such as `1.0.0` |
| `GET /api/v1/version`, notification footers, server transfer bundles | the Coolify release it implements, such as `4.7.10` |

API clients and upgrade checks compare the second with Coolify's releases, so it stays a Coolify version. Notable
changes are in [CHANGELOG.md](CHANGELOG.md), and the full notes of each release in [docs/releases/](docs/releases/).
Releases are published by [`.github/workflows/release.yml`](.github/workflows/release.yml): the `ghcr.io/devsolux/coolify-rs`
image for amd64 and arm64, and the installer files.

## Contributing and security

Contributions are welcome; [CONTRIBUTING.md](CONTRIBUTING.md) explains how, and [AGENTS.md](AGENTS.md) holds the rules
for coding agents. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Acknowledgements

Coolify shows what self-hosting can feel like. Point it at a server you own, and you get the experience people pay
platforms for: git push deploys, preview deployments, one-click services, managed databases with backups, automatic
TLS, logs, metrics and a terminal. It is open source under Apache-2.0, built in the open and shaped by a large,
friendly community.

coolify-rs exists because of that. Every behaviour here was first designed, built and tested by the Coolify
maintainers and contributors. Thank you, Andras and the whole Coolify community.

## License

Apache-2.0, the same as Coolify. coolify-rs includes files copied or generated from Coolify, which keep their
Apache-2.0 license; see [NOTICE](NOTICE). "Coolify" is a name of coolLabs, used here only to describe what this
project is compatible with.
