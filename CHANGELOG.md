# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Each release also names the Coolify releases whose databases it takes over. The full notes of each release, with
upgrade instructions, are in [docs/releases/](docs/releases/); where coolify-rs and Coolify still differ is in
[docs/KNOWN_LIMITATIONS.md](docs/KNOWN_LIMITATIONS.md).

## [Unreleased]

## [1.2.0] - 2026-12-10

### Added

- The server coolify-rs runs on can become a database host, shared with coolify-rs, its proxy and its applications,
  so an installation with one server can use database hosts
  ([ADR 0021](docs/decisions/0021-database-host-on-the-coolify-server.md)). The agent leaves the server's SSH,
  firewall, swap, kernel, Docker configuration and updates as they are, guards only its own ports, sizes the
  databases for a share of the memory (**Memory for Databases (%)**, 50 by default), and cleans up and watches only
  its own containers. Coolify keeps placing resources there and keeps its proxy. Every other server stays a
  dedicated host, as before.

### Fixed

- The database host settings form offered values the agent refuses for **Harden SSH** (`true`, `false`) and
  **Restart in Maintenance** (`true`, `false`). They are now `auto`, `force`, `off` and `auto`, `always`, `never`.

## [1.1.0] - 2026-12-10

### Added

- An Apple touch icon, so a home-screen bookmark on iOS shows the project icon.
- What's New shows this project's own release notes, from the `CHANGELOG.md` the build ships, so it works offline. A
  release links to its page on devsolux/coolify, and the running release is marked
  ([ADR 0020](docs/decisions/0020-product-identity-and-own-releases.md)).
- The browser title, the sidebar, the sign-in pages and the page's site metadata show the instance's
  name, or "Coolify" when it has none. Titles read "Update Settings | My Instance".
- Upgrades check every file of a release against the release's `SHA256SUMS` before anything is replaced, in the
  dashboard, in `install.sh` and in `upgrade.sh`. The release workflow publishes `SHA256SUMS` with the installer files
  (`scripts/release-assets.sh`).

### Changed

- A new project icon: stacked servers with an upward chevron. The favicon, the logo of the collapsed sidebar and the
  mobile bar, and the README use it.
- The web UI names the product Coolify instead of coolify-rs. The logo, the repository, the binary, the image
  `ghcr.io/devsolux/coolify-rs`, the `COOLIFY_RS_*` settings, container and volume names, paths and plugin
  identifiers keep their names.
- Settings → Updates offers two channels: Stable, the newest published release of devsolux/coolify that is not a draft
  or a prerelease (found through GitHub's API without an account, or in a mirror that `COOLIFY_RS_CDN` names), and
  Custom image, which only an instance admin installs, and only by hand. An instance on Preview, Nightly or an unknown
  channel reads as Stable. Check now, the badge, the schedule and every upgrade find the release the same way and use
  its exact tag.
- The installer reads the release's version once, downloads the files of that release's own tag, and no longer writes
  `COOLIFY_RS_VERSIONS_URL` or `COOLIFY_RS_UPGRADE_SCRIPT_URL` to `.env`. `scripts/install/versions.json` has no
  `nightly` entry.
- With `COOLIFY_RS_PULL=false`, automatic updates never run, and an upgrade started by hand needs the release's image on
  the server already.

### Removed

- **API:** `POST /api/feedback`. It now answers `404` as a route that does not exist, and sends nothing to Coolify
  Cloud, Discord or by mail. `POST /ui/help` is gone too.
- The Feedback item of the user menu, its form, and onboarding's "Contact support" button.
- "Sponsor us", the monthly sponsorship popup, and its Advanced Settings switch. The `is_sponsorship_popup_enabled`
  column keeps its value and is ignored.
- The Preview and Nightly update channels.
- The `PullChangelog` job. Changelog files it downloaded before are left in place and no longer read.

### Fixed

- The settings pages show a placeholder while their data loads. If the request fails, they show the error and
  Try Again instead of an empty pane. A 403 shows the 403 page.
- Error pages inside the app (the 403 of Admin and Terminal, and the 404 for an unknown OAuth provider or missing
  canvas data) cover the whole window, as upstream's do. Keyboard, shortcuts and screen readers reach only the error
  page, and the tab shows the instance's name alone.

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

[unreleased]: https://github.com/devsolux/coolify/compare/v1.2.0...HEAD
[1.2.0]: https://github.com/devsolux/coolify/releases/tag/v1.2.0
[1.1.0]: https://github.com/devsolux/coolify/releases/tag/v1.1.0
[1.0.1]: https://github.com/devsolux/coolify/releases/tag/v1.0.1
[1.0.0]: https://github.com/devsolux/coolify/releases/tag/v1.0.0
