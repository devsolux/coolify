# Plan: database hosts in coolify-rs

Status: agreed on 2026-12-02 and revised the same day (Appendix D lists the changes). Nothing here is implemented yet.

This plan ports database-deployer into coolify-rs. The deployer's logic runs on the server unchanged, and coolify-rs's web
UI replaces its command line and its own web console.

| | |
| --- | --- |
| Source | `database-deployer` at `a917bde` (2026-11-27, "db-project: export and import of one database as a portable file"): about 11,100 lines of Bash and Python. This is the revision to port. A later deployer change becomes a tracked item in `compat/dbhost/mapping.toml` (§13). |
| Target | coolify-rs at `7e0b34a`, which takes over Coolify 4.7.9. |
| Version | **1.0.0** for everything this plan adds: the crates, the agent, the protocol (`coolify-dbhost@1.0.0`) and the UI. coolify-rs stays at 1.0.0, and the feature ships in the 1.0.0 release notes (D12). |
| Reference server | **Zenyx Cloud 8**: 4 vCPU, 8 GB RAM, 150 GB disk, Ubuntu 24.04 on KVM. Its profile is in `deploy/zenyx-cloud-8/` (§4). |
| Design | Apple's Human Interface Guidelines, through the `apple-design` skill (§8). |

## Rules for the implementation

These three rules apply to every change made under this plan, in every milestone.

1. **Nothing refers to PLAN.md.** This file is a working plan, and it is deleted once every milestone is implemented.
   - No code, comment, test, fixture, document, ADR, `deploy/` file or UI text mentions it or its section numbers.
   - What has to outlive it moves to a permanent home before the work that needs it lands:

     | Content | Home |
     | --- | --- |
     | Decisions and their reasons | ADR 0016 (`docs/decisions/0016-database-hosts.md`) |
     | Behaviour, setup and operation | `docs/DATABASE_HOSTS.md` |
     | Port status and the deployer mapping | `compat/dbhost/mapping.toml`, `docs/PROJECT_STATE.md` |
     | The name map | `compat/dbhost/name-map.toml` |
     | Reference servers | `deploy/` |

   - Deleting PLAN.md must not break a link, a test or a build. A check in M8 greps the repository for `PLAN.md`.
2. **No legacy** in the database-hosts code (D11).
   - No adoption, no fallbacks, no deprecated aliases, no readers for old formats, and no switches for old behaviour.
   - No code named or marked `legacy`, and no "kept for compatibility" paths.
   - This covers only the new code. coolify-rs's existing compatibility with data from old Coolify versions stays as it
     is (AGENTS.md).
3. **Version 1.0.0 stays** (D12).
   - `Cargo.toml`, `frontend/package.json` and `scripts/install/versions.json` keep 1.0.0. New crates take
     `version.workspace = true`.
   - The protocol stays `coolify-dbhost@1.0.0`. Agent builds are told apart by their SHA-256, never by a version.
   - No "since 1.0.x" notes, and no version bump, tag or release as part of this work.

---

## 1. What we are building

database-deployer turns one dedicated Ubuntu 24.04 server into a managed database host for many projects:

- **Shared databases:**
  - one MySQL 8.4 and one PostgreSQL 16, 17 or 18 (with pgvector and pgBackRest), shared by all projects;
  - each project gets its own database and account; in MySQL it can instead get tenant databases under a prefix.
- **Redis:** one container per project.
- **TLS:** everywhere, signed by a CA that lives on the server.
- **Firewall:** a port guard in `DOCKER-USER`, so that only allowed addresses reach the database ports.
- **Backups:**
  - encrypted, with restic and pgBackRest, on the server and/or in S3;
  - point-in-time recovery;
  - guided restores that take a safety copy first;
  - export and import of a single database.
- **Monitoring:** health checks every 5 minutes with webhook alerts, and a weekly maintenance window.
- **Console:** a web console whose actions run through a root runner that accepts a fixed list of commands.

**The goal: the same logic, operated from a UI.** After the port:

- **The UI replaces SSH.** An operator does everything in coolify-rs's web UI: making a server a database host,
  projects, connection details, tests, new passwords, outside access, backups, restores, the firewall, settings and the
  activity log.
- **The logic is unchanged.** The server ends up with the same containers, SQL objects, configuration values, firewall
  rules, timers and backups as with database-deployer. Only the names that carried the deployer's own name change
  (D8).
- **The database contract is unchanged.** Clients see the same accounts, procedures (`managed.create_account` and the
  rest), TLS rules, connection values and error codes. The xSolux contract test passes against a coolify-rs host.

**Ground rules for this work:**

- **No legacy.** This is a new feature at 1.0.0, so nothing in it exists to stay compatible with older things (D11):
  - no adoption of servers that database-deployer set up;
  - no deployer command names on the host, and no `.env.prod` fallback;
  - no compatibility window between agent versions;
  - no upgrade chain for the new schema;
  - no `CONSOLE_*` keys, and no provider-specific key names.
- **Version 1.0.0** (D12).
- **Apple design** for every new page (D10, §8).
- **The Zenyx Cloud 8 is the reference server** (§4).

**Out of scope:**

- Coolify's standalone databases. They stay exactly as upstream has them.
- The deployer's web console: its accounts, scrypt, TOTP, sessions, Caddy proxy and the `console` module. coolify-rs's
  users, teams, roles, 2FA and sessions take their place.
- **Taking over a running database-deployer server.** Its data moves to a new coolify-rs database host, project by
  project, with export and import (§8.9).
- Operating systems other than Ubuntu 24.04, as in the deployer.
- A REST API for database hosts. The UI's own endpoints come first (§15).

---

## 2. Topology

```
 browser ──HTTPS──► coolify-rs (its own server, with its PostgreSQL)
                        │  SSH: one fixed command, pinned host key, root
                        ▼
                 database host (Zenyx Cloud 8)
                   coolify-dbhost agent + systemd timers
                   managed-mysql · managed-postgresql · redis-<project>
                        ▲
 application servers ───┘  TLS to the public ports, from allowed addresses only
```

- coolify-rs is the control plane. It never runs on a database host, and a database host never runs Coolify resources
  (D3).
- **The host keeps working without coolify-rs.** Backups, the WAL archive, health checks, alerts, maintenance and the
  port guard all run from timers on the host.
- **Applications connect over TLS.** They run on other servers, often Coolify servers of the same team, and connect to
  `PUBLIC_HOST` on the public ports with `verify-full`. A connection succeeds only from an allowed address.

---

## 3. Architecture decisions

**D1. A core feature, not a plugin.**

- Plugins cannot do this work. They cannot run commands on servers, have no timers, and reach only public HTTPS hosts
  (ADR 0010 §3, ADR 0011 §6).
- The deployer is root on a server by nature.
- ADR 0011 §6 allows server commands only "as a closed, declarative set of operations, each reviewed like an API
  endpoint, not as a shell". The deployer's console runner is already that, and this plan builds the same thing (D4,
  §6.2).
- A new ADR 0016 records the decision.

**D2. Off by default, and parity holds while it is off.**

- `COOLIFY_RS_DATABASE_HOSTS=on` turns the feature on. It is an environment variable, like `COOLIFY_RS_PLUGINS`.
- While it is off:
  - every route answers 404;
  - there is no nav entry and no server menu entry;
  - no command is sent;
  - the schema is not created on a database that has never had it.
- **The guards outlive the flag.** If the schema exists because hosts were enrolled before, the guards still apply even
  with the flag off: resource placement, proxy start, server delete and transfer (§10). Turning the flag off must not
  make it possible to put a Coolify proxy on a database host. At startup coolify-rs logs a warning that enrolled hosts
  exist while the feature is off.
- While the flag is on, Coolify's pages and API stay the same, and so do the commands sent to every other server.
  Only enrolled servers receive the new commands.
- Every divergence is listed in `docs/KNOWN_LIMITATIONS.md`.

**D3. Database hosts are dedicated servers.**

- A database host is an existing Coolify server that meets all of these:
  - it is validated and its host key is pinned;
  - its SSH user is root;
  - it runs Ubuntu 24.04 on KVM;
  - it has no Coolify resources and no Coolify proxy;
  - it is not the server coolify-rs runs on.
- While a server is enrolled, coolify-rs refuses to place Coolify resources on it or to start a proxy there.
- The reasons:
  - the port guard drops every published port it does not know, so Coolify's proxy and apps would be cut off;
  - the deployer sizes memory for the whole machine (§4);
  - the maintenance window restarts containers.

**D4. The host runs an agent: the deployer's logic, written in Rust.**

The agent is a new binary, `coolify-dbhost` (in `apps/coolify-dbhost`), which coolify-rs installs on the host. It
implements:

- every deployer command: the setup modules, projects, backup, restore, firewall, health checks, maintenance, alerts and
  the capacity plan;
- the closed request set of `console-runner.py`.

Why the logic has to run on the host:

- **Independence from coolify-rs.** Backups, the WAL archive, health checks, alerts and maintenance must keep running
  while coolify-rs is down or unreachable. In the deployer they are systemd timers on the host.
- **Boot order.** The port guard must be in place at boot, before Docker publishes a port (the firewall unit runs before
  `docker`). Only code on the host can do that.
- **Durable jobs.** A restore can run for hours, and coolify-rs jobs are tokio tasks that a restart drops
  (KNOWN_LIMITATIONS: "Background work runs in the coolify-rs process"). On the host, jobs run under systemd and survive
  coolify-rs restarts and dropped SSH connections, as the deployer's runner does.

Rejected alternatives:

- **Agentless scripts sent over SSH.** The guard would not be in place at boot, backups and alerts would stop with
  coolify-rs, and a restart would kill a running restore.
- **Installing the deployer's Bash scripts.** The logic would not live in this project, and reviewers would need two
  languages.
- **A plugin.** See D1.

**D5. The agent calls the same tools with the same arguments, through argv only.**

- The agent calls the tools the deployer calls, with the same arguments: `docker`, `openssl`, `iptables` and
  `ip6tables`, `systemctl`, `systemd-run`, `ufw`, `curl`, `ss` and `journalctl`.
- It calls them through `std::process::Command` with an argument array, never through a shell.
- SQL runs through `docker exec … mysql|psql`, as in the deployer, with values escaped the deployer's way and covered
  by tests.
- serde replaces `jq`.
- Using the same tools keeps the effects, outputs and error messages the same.

**D6. The host stays the source of truth.**

- What lives on the host:
  - the configuration, in `/etc/coolify-dbhost/host.env` (mode 0600);
  - the project registries, under `/data/…`;
  - the secrets, under `/etc/coolify-dbhost` and in the registries;
  - the alert state, under `/var/lib/coolify-dbhost/alerts`.
- What coolify-rs keeps:
  - the enrollment;
  - a cache of what it last read, without secrets;
  - job records;
  - its own audit rows.
- coolify-rs never stores database passwords, the backup key, the S3 secret or the webhook URL. A secret entered in the
  UI travels to the host inside one request and is written only there.

**D7. Transport: one fixed command, with the request in a quoted heredoc.**

coolify-rs calls the agent through `Remote::run`, `Remote::run_streaming` or `Remote::open_command`. All of them use
the pinned host key and spawn ssh with an argument array. The script itself is a constant:

```sh
exec /usr/local/lib/coolify-dbhost/coolify-dbhost rpc <<'COOLIFY_DBHOST_EOF'
<the JSON request in base64, 76 columns per line>
COOLIFY_DBHOST_EOF
```

- **Nothing from a request becomes shell syntax.** Base64 has no character that a quoted heredoc interprets, and it
  cannot contain the delimiter.
- **Secrets stay out of argv,** so they never show in `ps`.
- **The pattern is not new.** `Remote::copy_file` uses the same one (`crates/coolify-remote/src/exec.rs` l.545-610).
- **The agent checks every field again,** as `console-runner.py` does, so the API's checks are not the only line of
  defence.
- **The SSH user must be root.** coolify-remote rewrites a non-root user's script for sudo line by line, so a heredoc
  body would first have to be verified (§15).
- **Following a job uses one streaming connection,** not one connection per poll (§7.2). coolify-remote opens a new SSH
  connection for each command (KNOWN_LIMITATIONS), so polling would open one every second.
- **Downloads use the same script.** An export is read with `open_command` and the `export_read` action; the agent
  checks the file name and streams the file. No path from a request reaches `Remote::open_read`.

**D8. Names on the host: logic and contract unchanged, product names new.**

- **What stays.** Everything clients, data and the ported SQL depend on keeps the deployer's name:
  - the data layout under `/data` (`managed-mysql`, `managed-postgresql`, `redis`, `client`);
  - the container names and the `databases` network;
  - the `DB-GUARD` chain;
  - the `managed` schema, its tables and procedures, and the internal accounts (`deployer_*`);
  - the reserved names;
  - the keys of `connection.env` and `project.conf`;
  - manifest format 3, the restic tags, the pgBackRest stanza `main` and the 16-hex server id.
- **What gets the product's name.** Paths, units, images, labels and command names that carried "database-deployer"
  now carry "coolify-dbhost". The full map is in §6.6.
- **Why.** No old deployment has to keep working (D11), so the old product's name has no reason to stay where operators
  see it. Names inside the engines and on the network are the contract, so they stay.

**D9. coolify-rs's data goes in its own schema, `coolify_rs_dbhosts`.**

- coolify-rs creates the schema at startup, while the feature is on, as it does for `coolify_rs_plugins`
  (`crates/coolify-plugins/src/store.rs` l.12-95).
- The schema never touches Coolify's tables, never adds to `bootstrap::MIGRATIONS`, and has no foreign keys into
  Coolify's tables.
- Coolify can still take the database back; it never reads the schema.
- The schema is defined once, at 1.0.0, with `CREATE … IF NOT EXISTS` and no `ALTER … ADD COLUMN` upgrade chain (D11).

**D10. The UI is coolify-rs's own pages, designed with Apple's Human Interface Guidelines.**

- The pages live under the server page at `/server/{uuid}/database-host[/{sub}]`, and a list lives at
  `/database-hosts`.
- They follow the pattern of the plugin pages (`ServerPlugins`, `SettingsPlugins`): the router entry, a server menu
  group, and nav gating.
- **The HIG is the design basis**, applied through the `apple-design` skill (§8).
  - These pages sit inside coolify-rs's chrome, so familiar components carry navigation and controls: the app's nav,
    buttons, inputs and dialogs.
  - The pages' identity lives in one defining element, the recovery timeline (§8.1).
- The UI renders what the API returns. Rules (validation, sizing, capacity, what a change will restart) live in Rust,
  and the UI shows their answers.

**D11. No legacy.** Nothing here keeps something old working:

- **No adoption of database-deployer servers.** A database host is always set up by coolify-rs from an empty server.
  Data moves with export and import.
- **No deployer command names on the host.** There is no `db-project`, `db-backup`, … and no `deploy.sh`. The agent's
  own commands (`coolify-dbhost project …`) are the emergency path over SSH.
- **Configuration:**
  - no `.env.prod` fallback;
  - no `CONSOLE_*` keys;
  - no provider-specific key names: `STRATO_S3_*` becomes `BACKUP_S3_*`, with STRATO HiDrive kept as the default
    endpoint.
- **No compatibility window between agent builds.** coolify-rs talks only to the exact agent build it carries (D12).
- **No upgrade chain** for `coolify_rs_dbhosts` (D9).
- **Formats:**
  - restore reads only manifest format 3, which is what the deployer writes today;
  - the deployer's own compatibility code is not ported, except where it supports today's engines. The PostgreSQL 16 to
    18 differences, for example the `datlocale` and `daticulocale` columns, are kept.

**D12. Version 1.0.0.**

- The new crates and the agent use `version.workspace = true`, which is 1.0.0. The frontend stays at 1.0.0, and so does
  `scripts/install/versions.json`.
- The protocol is `coolify-dbhost@1.0.0`, as the plugin interface is `coolify-rs:plugin@1.0.0`.
- **The agent build is identified by its SHA-256.**
  - The version will not change during this work, so it cannot tell builds apart.
  - coolify-rs carries the hash of the agent it bundles.
  - `agent_info` reports the running binary's hash.
  - Any difference means "Update agent" (§6.1).
- The feature is described in `docs/releases/v1.0.0.md`. There is no version bump and no tag (§14, M8).

---

## 4. Reference server: Zenyx Cloud 8

Every size is derived from the real server, as in the deployer. The Cloud 8 is the server this plan is measured on: the
deployer was built for it, and its numbers are the acceptance values.

| Fact | Value |
| --- | --- |
| Plan | Zenyx Cloud 8 |
| CPU, RAM, disk | 4 vCPU; 8 GB, reported as about 7923 MB; 150 GB |
| OS | Ubuntu 24.04 LTS on KVM |

`deploy/zenyx-cloud-8/` holds:

| File | Contents |
| --- | --- |
| `README.md` | The runbook: ordering, DNS, the provider's firewall, adding the server to coolify-rs, enrolling it, the settings to choose, and what to check afterwards. |
| `profile.toml` | The machine facts and the expected sizing, as a fixture for tests (§12). |

### Expected sizing

Every value on `auto`, both engines on. These numbers were produced by the deployer's own generators at `a917bde`:
`capacity-plan.sh`, `generate-mycnf.sh` and `generate-pgconf.sh`, run with `DD_TOTAL_RAM_MB=7923 DD_CPU_COUNT=4
DD_DISK_GB=150`. They match the deployer's README.

**Memory**

| Use | Size |
| --- | --- |
| System, Docker, SSH and health checks | 600 MB |
| MySQL, with a 1920 MB buffer pool (25%, 1 instance) | 2270 MB |
| PostgreSQL, with 1188 MB `shared_buffers` (15%) and 50 connections | 1738 MB |
| File cache | 792 MB |
| **Left for Redis** | **2523 MB: 9 Redis at the default 256 MB** |

**Disk**

| Use | Backups on S3 only | Backups also on the server |
| --- | --- | --- |
| System, images and swap (swap 1980 MB) | 12 GB | 12 GB |
| Kept free (20%) | 30 GB | 30 GB |
| Backups on this server | 0 GB | 36 GB |
| **Left for data, WAL and binary logs** | **108 GB** | **72 GB** |

**Engines**

| Setting | Value |
| --- | --- |
| MySQL `max_connections` | 108 |
| MySQL `thread_cache_size` | 35 |
| MySQL redo log | 960 MB |
| MySQL `temptable_max_ram` | 480 MB |
| MySQL `table_definition_cache` | 15200 |
| MySQL `table_open_cache` and `innodb_open_files` | 17075 |
| MySQL `open_files_limit` | 65536 |
| MySQL purge threads | 2 |
| MySQL `performance_schema` | off (below 12 GB) |
| MySQL expected databases | 66 |
| PostgreSQL `max_connections` | 175 |
| PostgreSQL `effective_cache_size` | 3565 MB |
| PostgreSQL `work_mem` | 9 MB |
| PostgreSQL `maintenance_work_mem` | 247 MB |
| PostgreSQL `max_wal_size` | 3 GB |
| PostgreSQL parallel workers | 4, 2 per gather |
| Redis default limit | 256 MB |

**Recommended choices for the Cloud 8** (the deployer's defaults leave backups off):

- **Backups:** both on the server and in S3. The server copy makes restores fast. S3 keeps the data when the server is
  lost, and turning it on sets `BACKUP_SERVER_DAYS` to 7.
- **Engines:** PostgreSQL 18; both engines on.
- **Times:** maintenance on Sunday at 03:30 UTC, and the server's timezone in UTC.

**Notes:**

- The 600 MB system share was measured with the deployer's console running (about 200 MB). A coolify-rs host has no
  console but runs Coolify's Sentinel, so the share stays as the deployer measured it.
- The deployer's acceptance rule "a Cloud 8 must leave room for at least four Redis" becomes a test on this profile.

---

## 5. Where the code goes

### New code

| Path | Contents |
| --- | --- |
| `crates/coolify-dbhost` | Pure logic shared by coolify-rs and the agent, with no I/O, unit-tested on any OS. See the list below this table. |
| `apps/coolify-dbhost` | The agent binary: the setup modules, the commands, `rpc`, jobs on the host, locks (`flock` through a safe crate), and calls to external tools. It runs on Linux only, but compiles everywhere, so `cargo test` and clippy run on macOS. Built for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`. |
| `crates/coolify-dbhost-control` | coolify-rs's side (§7): enrollment, agent upload and update, the `rpc` client over coolify-remote, job records and following, the status poller and the cache. It holds its own `Db` handle, because `Jobs` keeps `db` private. It gets a pinned `Target` from `ServerInfo::target` (`crates/coolify-jobs/src/server.rs` l.140). A separate crate keeps all non-upstream code out of the ported crates (ADR 0001). |
| `crates/coolify-api/src/ui_database_hosts/` | Session endpoints under `/ui/database-hosts/…`, merged like `ui_plugins::routes` (`routes/mod.rs` l.3950-3982), behind `ui_guard` plus role checks. They are not in `ROUTES`, because `tests/route_inventory.rs` allows upstream routes only. |
| `frontend/src/pages/DatabaseHosts*.svelte`, `ServerDatabaseHost*.svelte`, `components/dbhost/*` | The pages in §8. |
| `compat/dbhost/` | The reference material: the deployer revision pin, the name map of §6.6, golden outputs generated from the deployer, the mapping registry and the lab. |
| `deploy/zenyx-cloud-8/` | The reference server's profile (§4). Other server profiles go in `deploy/` beside it. |
| `docs/decisions/0016-database-hosts.md`, `docs/DATABASE_HOSTS.md` | The ADR and the user guide. |

`crates/coolify-dbhost` holds:

- **The configuration model:** every `host.env` key, `apply_defaults` and `apply_sizing`.
- **Validation:** `validate_config`, `is_source`, `is_host_name`, project names and the reserved names.
- **The request protocol:** the types, versions, error codes and per-action checks (§6.2).
- **Generators:** `my.cnf`, `postgresql.conf`, `pg_hba.conf`, `pgbackrest.conf`, `redis.conf`, the Compose files, the
  provisioning SQL and the procedures.
- **Calculations:**
  - the capacity plan;
  - the retention and free-space order;
  - manifest format 3;
  - the restorable periods;
  - alert payloads;
  - the firewall rule set.
- **Assets:** the deployer's templates, Compose files, `config/*` and SQL, embedded with `include_str!`. They are copied
  once with the name map of §6.6 applied, and otherwise unchanged.

### Changed code (small and reviewed)

- `crates/coolify-api/src/place_resource.rs`, the destination pickers and the proxy start: refuse on an enrolled host.
- `crates/coolify-api/src/server_delete.rs` and server transfer: refuse while the server is enrolled.
- `frontend/src/lib/router.svelte.ts`, `App.svelte`, `lib/nav.ts`, `lib/serverMenu.ts` and `pages/ServerSection.svelte`:
  add entries, gated by `/ui/database-hosts/nav` as the Plugins entries are gated by `/ui/plugins/nav`.
- `apps/coolify-rs/src/main.rs`: the flag, the schema and the poller.
- `rust-toolchain.toml`: add both musl targets.
- `Makefile`: a `dbhost-agent` target that builds the agent in a Linux container.
- The container build and the release workflow: build both agent binaries and bundle them with their SHA-256 sums.

### Not changed

- `ROUTES` and `bootstrap::MIGRATIONS`.
- Any upstream table.
- The commands Coolify sends to any server that is not enrolled.
- The version numbers (D12).

---

## 6. The host side

### 6.1 Installing and updating the agent

- **Upload:**
  1. coolify-rs uploads the binary for the host's architecture with `Remote::copy_file` to
     `/usr/local/lib/coolify-dbhost/coolify-dbhost.new`.
  2. It compares `sha256sum` with the hash it carries.
  3. It moves the file into place with `mv`, which is atomic. The result is owned by root:root with mode 0755.
- **Identity:**
  - `agent_info` returns the version (1.0.0), the protocol (`coolify-dbhost@1.0.0`), the binary's SHA-256 and the
    architecture;
  - coolify-rs compares the protocol and the hash with what it carries.
- **A mismatch** is the "Update agent" state:
  - `agent_info`, `job_status`, `job_follow` and `job_list` keep working, so running jobs stay visible;
  - everything else is refused until the agent is updated;
  - there is no compatibility window (D11);
  - updating is a job, started by "Update Agent", and never happens on its own (§15).
- **No downloads:** the agent never downloads code. It pulls images as the deployer pulls them, with pinned tags.

### 6.2 Operations: a closed set

There are two kinds, as in `console-runner.py`.

**Reads.** They answer within 45 s (`RunOptions::timeout`) and take only the locks the deployer takes:

| Group | Reads |
| --- | --- |
| Status | `overview`, `watchdog`, `capacity`, `firewall` |
| Databases | `databases` (`list --all`), `database_show` (secrets; admins only) |
| Backups | `backups`, `backup_show`, `pitr` |
| Configuration | `settings` (redacted), `settings_check` (the effect of a change, without applying it), `plan`, `preflight` |
| Files | `export_read` (streams one export file) |
| Jobs and agent | `job_status`, `job_list`, `agent_info` |
| Recovery | `recover_runs` (with the S3 settings and key sent in the request) |

**Writes.** Each one becomes a job on the host:

| Group | Writes |
| --- | --- |
| Settings and modules | `settings_set`, `module` (one module, optionally applied now) |
| Projects | `database_create`, `database_test`, `database_rotate`, `database_allow`, `database_deny`, `database_resize`, `database_delete`, `database_export`, `database_import` |
| Backups | `backup_run`, `backup_verify`, `backup_sync`, `backup_free_space`, `backup_unpause` |
| Restore | `restore` |
| Firewall | `firewall_allow`, `firewall_deny` |
| Maintenance and alerts | `maintenance_run`, `alert_test`, `key_saved` |
| Host lifecycle | `enroll`, `recover`, `agent_update`, `remove` |

**Request and answer:**

```json
{"protocol": "coolify-dbhost@1.0.0", "id": "<uuid>", "action": "database_create",
 "args": {"name": "shop", "engines": ["mysql", "redis"], "memory": 256},
 "confirm": null, "secrets": {}}
```

- A read answers `{"ok": true, "data": …}`.
- A write answers `{"ok": true, "job": {"id": …, "state": "queued"}}`.
- A refusal answers `{"ok": false, "error": {"code": …, "field": …, "message": …}}`. The codes are `invalid`,
  `conflict`, `not_found`, `refused` (a precondition), `busy`, `agent_mismatch` and `failed`.
- `message` is the deployer's text, and the UI shows it at the field.
- Every answer is parsed with size limits. For coolify-rs, the host is untrusted input.

**Preconditions.** The agent checks each write's preconditions as `console-runner.py` does:

- tenant databases only with MySQL;
- memory and cache-only only with Redis;
- extensions only with PostgreSQL;
- a delete always drops the data for PostgreSQL and Redis;
- `restore`:
  - MySQL to a point in time needs a single database;
  - `run` needs `from`;
  - with no run, a point in time picks the repository itself;
  - `as` is only for a single database or a Redis, and needs a different name;
  - Redis has no point in time;
  - `with_accounts` only with a restore of the whole MySQL server.

**Confirmations.** Typed confirmations are checked twice: in coolify-rs, and again in the agent in constant time, as
`confirmed()` does.

### 6.3 Jobs on the host

**Start.** `rpc` checks a write, writes `/var/lib/coolify-dbhost/jobs/<id>/request.json` (mode 0600) and starts:

```
systemd-run --unit=coolify-dbhost-job-<id> --collect --quiet /usr/local/lib/coolify-dbhost/coolify-dbhost job run <id>
```

It answers at once, as the console's HTTP 202 did.

**Locks.** A job takes the deployer's locks (`coolify-dbhost-data.lock`, `coolify-dbhost-setup.lock`) wherever the
scripts take them. While it waits for one, its state is `waiting`, shown as "Waiting for another task".

**Log.**

- Each line is JSON: `{ts, level: step|ok|info|warn|error, component, msg}`.
- The lines go to `log.jsonl`, one for each of the deployer's `log_*` calls.
- Lines that mark progress carry `progress: {done, total}` where the deployer knows the count: modules, backup items,
  databases.
- Secrets are redacted before anything is written.

**State.** A state file holds queued | waiting | running | succeeded | failed, the exit code and the timings.

**Reading jobs.**

- `job follow <id> --offset N` streams new lines until the job ends.
- `job status <id> --offset N` returns new lines, up to 256 KiB per call.
- `job list` returns every job of the last 14 days, the console's retention.
- Maintenance cleanup removes older jobs.

**Secrets in requests.** The job deletes `request.json` as soon as it has read it. The secrets in a request (the S3
key, the webhook URL, a backup key during recovery) never reach the log.

### 6.4 Timers

The timers are the deployer's, with product names:

| Unit | When |
| --- | --- |
| `coolify-dbhost-firewall.service` | at boot, before `docker` |
| `coolify-dbhost-backup.timer` | `BACKUP_ONCALENDAR`, persistent |
| `coolify-dbhost-backup-verify.timer` | Wednesday 04:30 |
| `coolify-dbhost-maintenance.timer` | `MAINTENANCE_ONCALENDAR`, not persistent |
| `coolify-dbhost-watchdog.timer` | every 5 minutes |
| `coolify-dbhost-alert@.service` | the `OnFailure` handler |

### 6.5 Setup modules

| Module | What it does |
| --- | --- |
| `preflight` (00) | Checks the server, the configuration, DNS and the S3 bucket |
| `harden` (01) | Docker, ufw, the port guard, fail2ban, sshd, sysctl, swap, THP, earlyoom, telemetry off, time, unattended upgrades, journald |
| `mysql` (02) | The managed MySQL 8.4 |
| `postgresql` (03) | The managed PostgreSQL |
| `redis` (04) | Every project's Redis |
| `backups` (05) | The backup key, the repositories and the WAL archive |
| `monitoring` (06) | Alerts, journald, maintenance and the health checks |

- The deployer's module 07 (console) is not ported.
- `deploy status`, `deploy plan` and `deploy recover [RUN]` work as in `deploy.sh`.
- Every module stays idempotent: a second run with nothing changed restarts nothing, and a test checks that.
- A change that needs a restart is flagged (for example `mysql-restart-required`). It waits for the maintenance window
  unless the user picks "Apply now".

### 6.6 What changes on the host compared with database-deployer

These are deliberate. They are recorded in `docs/DATABASE_HOSTS.md` and `compat/dbhost/name-map.toml`.

**The name map (D8).** The golden-file generator applies the same map to the deployer's outputs (§12).

| database-deployer | coolify-dbhost |
| --- | --- |
| `/etc/database-deployer`, `deployer.env`, and the checkout's `.env` / `.env.prod` | `/etc/coolify-dbhost`, `host.env` (one file, written only by the agent) |
| `/var/lib/database-deployer` | `/var/lib/coolify-dbhost` |
| `/usr/local/lib/database-deployer` | `/usr/local/lib/coolify-dbhost` |
| `/var/backups/database-deployer` (the `BACKUP_DIR` default) | `/var/backups/coolify-dbhost` |
| `/run/lock/database-deployer-{data,setup}.lock` | `/run/lock/coolify-dbhost-{data,setup}.lock` |
| units `db-firewall`, `db-backup`, `db-backup-verify`, `db-maintenance`, `db-watchdog`, `db-alert@` | `coolify-dbhost-firewall`, `-backup`, `-backup-verify`, `-maintenance`, `-watchdog`, `-alert@` |
| commands `db-project`, `db-backup`, `db-restore`, `db-firewall`, `db-watchdog`, `db-maintenance`, `db-alert`, `deploy.sh`, `capacity-plan.sh` | `coolify-dbhost project`, `backup`, `restore`, `firewall`, `watchdog`, `maintenance`, `alert`, `deploy`, `capacity`, with the same subcommands, options, exit codes and `--json` output |
| images `database-deployer/*` | `coolify-dbhost/*`, with the same tags |
| label `database-deployer.engine` | `coolify-dbhost.engine` |
| CA inside containers: `/etc/ssl/certs/database-deployer-ca.pem` | `/etc/ssl/certs/coolify-dbhost-ca.pem` |
| drop-in files named `*database-deployer*` (sshd, fail2ban, apt, sysctl, journald) | the same files, named `*coolify-dbhost*` |
| keys `STRATO_S3_ENDPOINT`, `_REGION`, `_BUCKET`, `_PREFIX`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY` | `BACKUP_S3_ENDPOINT`, `_REGION`, `_BUCKET`, `_PREFIX`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY`, with the same defaults and checks: `https://s3.hidrive.strato.com` and `eu-central-1` by default, and the STRATO website URL refused as an endpoint |
| keys `CONSOLE_ENABLED`, `CONSOLE_DOMAIN`, `CONSOLE_LOCAL_PORT`, `CONSOLE_ALLOWED_SOURCES`, `ACME_EMAIL`, `CONSOLE_TOTP_REQUIRED` | removed |

**Other differences:**

- **No console.** There is no console container, no Caddy and nothing published on 80/443, so the port guard opens
  neither port.
- **Task logs are cleaned up by maintenance** after 14 days. The console did this for its own jobs.
- **A lockout guard for `harden`.**
  - The agent reads the address coolify-rs connects from (`SSH_CONNECTION`).
  - It refuses an `SSH_ALLOWED_CIDRS` that leaves that address out, and adds the address to `FAIL2BAN_IGNORE_IPS`.
  - After sshd and ufw reload, coolify-rs must open a new connection within 2 minutes.
  - If it cannot, a `systemd-run --on-active=120` timer puts the previous sshd and ufw configuration back.
  - The deployer's sshd settings (`MaxStartups 30:30:100`, `MaxSessions 50`) already allow coolify-rs's pattern of short
    connections.

---

## 7. The control plane in coolify-rs

### 7.1 Schema `coolify_rs_dbhosts`

**`hosts`**

| Column | Notes |
| --- | --- |
| `id`, `uuid` | |
| `server_id` | Coolify's `servers.id`, with no foreign key |
| `team_id` | |
| `state` | `enrolling`, `ready`, `degraded`, `agent_mismatch`, `updating`, `removing` or `error` |
| `agent_sha256` | |
| `server_ident` | The 16-hex server id |
| `engines` | |
| `enrolled_by`, `created_at`, `updated_at` | |

**`observations`**

| Column | Notes |
| --- | --- |
| `server_id` | Coolify's `servers.id`; with `kind`, the primary key |
| `kind` | `overview`, `databases`, `backups`, `pitr`, `firewall`, `settings`, `watchdog` or `capacity` |
| `payload` | jsonb, never with secrets: a secret setting is stored as `{"set": true}` |
| `observed_at`, `error` | |

**`jobs`**

| Column | Notes |
| --- | --- |
| `id` | The same uuid as on the host |
| `server_id`, `team_id`, `user_id`, `action` | `server_id`, not a host id: the server check runs before there is a host |
| `summary` | jsonb: the arguments, without secrets |
| `state`, `exit_code`, `progress` | |
| `host_offset` | The byte offset in the host's `log.jsonl` copied so far; following resumes from it |
| `created_at`, `started_at`, `finished_at` | Index on `(server_id, created_at DESC)` |

**`job_lines`**

| Column | Notes |
| --- | --- |
| `job_id`, `seq` | The primary key; `seq` counts from 1 per job, so the UI asks for lines after the last it has |
| `ts`, `level`, `component`, `msg` | One line of the host's log, as written there (secrets already redacted) |

The whole log is kept for the job's 14 days, instead of a tail: a restore's log is what the operator reads afterwards.

**`audit`**

| Column | Notes |
| --- | --- |
| `id`, `server_id`, `team_id`, `user_id` | |
| `action`, `target`, `outcome` | |
| `ip`, `user_agent`, `created_at` | |

This is a table of our own instead of upstream's `audit_events`, so no foreign action names land in Coolify's tables.

**Retention.**

- Jobs: 14 days, as on the host.
- Observations: replaced on every read.
- Audit: kept.

### 7.2 Polling, following and reconciliation

- **Poller.** A poller started in `main.rs`, like `spawn_status_poller`, refreshes each ready host's overview every
  60 s. It is not a `KernelJob`, so upstream's scheduler tables get no new rows.
- **On-demand refreshes.** The other observations refresh when a page asks for them, and after every job that changes
  them. For example, the databases list refreshes when a project is created.
- **Following jobs.** For each running job, coolify-rs holds one `job follow` stream (`run_streaming` with a `Tap`). If
  the stream drops, it reconnects from the stored offset. The browser polls coolify-rs every second, as
  `ServerActivityDialog.svelte` does; that is cheap, because it reads the job row and never reaches the host.
- **After a restart.** At startup coolify-rs calls `job list` on each host and follows whatever is still running, so a
  restart loses nothing.
- **Unreachable hosts.** The state becomes `degraded`, and the last observation is shown with its age. The host itself
  keeps working.

### 7.3 Endpoints

All endpoints share these rules:

- they live under `/ui/database-hosts`;
- they use session and CSRF through `ui_guard`;
- they are scoped to the team: the host's server must belong to the caller's team;
- they answer 404 while the feature is off.

Write endpoints answer `202 {job}`. Lists are paginated with `?page=`.

**Hosts and enrollment**

| Method and path | Purpose | Role |
| --- | --- | --- |
| `GET /ui/database-hosts/nav` | Whether the feature is on | member |
| `GET /ui/database-hosts` | The list of hosts | member |
| `GET /ui/database-hosts/eligible-servers` | Servers that can become hosts, and why the others cannot | admin |
| `POST /ui/database-hosts/preflight` | Upload the agent, then module 00 (read) | admin |
| `POST /ui/database-hosts/check` | Validate a proposed configuration: field errors and the capacity plan for the server's hardware | admin |
| `POST /ui/database-hosts` | Enroll: modules 01 to 06 | admin + password, job |
| `POST /ui/database-hosts/recover/runs` | List the runs in S3 for recovery | admin |
| `POST /ui/database-hosts/recover` | `deploy recover [RUN]` | admin + password, job |
| `DELETE /ui/database-hosts/{uuid}` | Remove the host (§14, M7) | admin + password + typed name, job |
| `POST /{uuid}/agent/update` | Update the agent | admin, job |

**Status**

| Method and path | Purpose | Role |
| --- | --- | --- |
| `GET /{uuid}/overview` | Overview | member |
| `GET /{uuid}/capacity` | Capacity plan | member |
| `GET /{uuid}/watchdog` | Health checks | member |
| `POST /{uuid}/alerts/test` | Send a test alert | admin, job |
| `POST /{uuid}/backup-key/saved` | Record that the key is saved | admin |
| `GET /{uuid}/ca.pem` | The CA certificate (public material) | member |

**Databases**

| Method and path | Purpose | Role |
| --- | --- | --- |
| `GET /{uuid}/databases` | The list | member |
| `GET /{uuid}/databases/{p}/{e}` | Connection details; audited | admin (read:sensitive), `no-store` |
| `POST /{uuid}/projects/check` | Name, engines and options checked as you type, and the resulting names | admin |
| `POST /{uuid}/projects` | Create | admin, job |
| `POST /{uuid}/databases/{p}/{e}/test` | Test | admin, job |
| `POST /{uuid}/databases/{p}/{e}/password` | New password (typed name) | admin, job |
| `POST /{uuid}/databases/{p}/redis/allow` | Open a port | admin, job |
| `POST /{uuid}/databases/{p}/redis/deny` | Close the port | admin, job |
| `PATCH /{uuid}/databases/{p}/redis/memory` | Change the memory limit | admin, job |
| `DELETE /{uuid}/databases/{p}/{e}` | Delete (typed name, `drop`) | admin + password, job |
| `POST /{uuid}/databases/{p}/{e}/export` | Export | admin, job |
| `GET /{uuid}/exports/{file}` | Download an export, streamed through `open_command` and `export_read` (D7) | admin |
| `POST /{uuid}/databases/{p}/{e}/import` | Import (typed name) | admin, job |

**Backups and restores**

| Method and path | Purpose | Role |
| --- | --- | --- |
| `GET /{uuid}/backups`, `GET /{uuid}/backups/{run}` | Runs and their parts | member |
| `GET /{uuid}/pitr` | Restorable periods | member |
| `POST /{uuid}/backups` | Back up now | admin, job |
| `POST /{uuid}/backups/verify` | Check and test-restore | admin, job |
| `POST /{uuid}/restores` | Restore (typed item) | admin + password, job |

**Firewall, settings and activity**

| Method and path | Purpose | Role |
| --- | --- | --- |
| `GET /{uuid}/firewall` | Who may reach what | member |
| `GET /{uuid}/firewall/servers` | The team's Coolify servers and their addresses, for "Allow Servers" | admin |
| `POST /{uuid}/firewall/rules`, `DELETE /{uuid}/firewall/rules` | Custom rules | admin, job |
| `GET /{uuid}/settings` | Settings (secrets as set or unset) | member |
| `POST /{uuid}/settings/check` | Field errors, the modules that would run, whether a restart would wait | admin |
| `PATCH /{uuid}/settings` | Save | admin, job |
| `POST /{uuid}/modules/{module}` | Run a module again, optionally applied now | admin, job |
| `GET /{uuid}/jobs`, `GET /{uuid}/jobs/{id}?offset=` | Activity | member |

**Roles.**

- `ui_guard` gives admins and owners read, write, deploy and read:sensitive; members get read (ADR 0007).
- Members can use every GET except the connection secrets and export downloads. Admins and owners can do everything.

**Confirmations.**

- "Password" means the existing confirm-with-password pattern for destructive actions (`ConfirmModal.svelte`).
- "Typed name" means the deployer's exact-name confirmation.

**Export files.**

- The file name must match the agent's pattern for export names.
- The agent resolves the path inside the exports directory itself.

**Limits.** The host's locks run jobs one after another. coolify-rs refuses a new write while 10 jobs are already
queued for the host.

### 7.4 Validation

- The `check` endpoints and every write run the same rules from `coolify-dbhost`. The agent runs them again.
- A failure answers 422 with per-field errors, in the shape `ApiError.field()` reads.
- If the agent refuses a request that coolify-rs accepted, one of the two has a bug; the refusal is logged as an error.

---

## 8. UX and UI: Apple design

The pages are coolify-rs's own, so the whole `apple-design` skill applies (its "In coolify-rs" rule). This is a web app:
the HIG principles and foundations apply (accessibility, color, typography, layout, writing), and Apple's platform
chrome, such as the menu bar, does not.

### 8.1 Purpose and point of view

- **The single job.** These pages keep every project's data safe and recoverable, and make that visible.
- **The thesis.** Each screen answers "Is everything healthy, and how far back can I go?"
- **The signature element: the recovery timeline.**
  - A horizontal band for each engine and repository, from the oldest restorable moment to now.
  - It marks full backups, differential backups and safety copies.
  - It flags gaps in the WAL archive or the binary logs.
  - It appears on the Overview, larger on Backups, and as the time picker of the restore flow.
- **Everything else stays quiet.** The app's components carry navigation and controls, as the skill's branding rule
  says.

### 8.2 Design system

No new visual language: these pages use the app's tokens, so they look at home in coolify-rs.

| Element | Rule |
| --- | --- |
| Color | Only the app's semantic tokens from the vendored CSS: surfaces, text, muted text, accent, success, warning and error, in light and dark. No hard-coded values. One color means one thing: the accent is "restorable" and the primary action; warning and error are reserved for status. |
| Type | The app's typeface and scale: page title, section title, body, secondary. Tabular numerals for sizes, times and counts. Monospace for connection values, commands and logs. Secondary text is never below 12 px. |
| Layout | An 8 px grid. Forms are at most 640 px wide; tables use the full width. Sections are grouped the way the app's boxes group them. Rare options sit behind "Advanced". |
| Icons | Only the app's generated set (`Reicon`). No new SVGs. |
| Motion | None beyond the app's own transitions. Progress animates only while work runs. `prefers-reduced-motion` is respected. |
| Appearance | Light and dark, following the app's existing theme setting. |

### 8.3 Interaction patterns

| Pattern | Use |
| --- | --- |
| **Sheet** (modal, one short task) | New Project, Connection, New Password, Memory Limit, Open Port, Export, Import, Delete. A clear Cancel, Esc closes it while nothing is being submitted, and focus is trapped inside and returned on close (`src/lib/focus.ts`). Full screen at compact widths. |
| **Full page with steps** | Multi-step flows: Make Database Host, Restore, Recover. "Step 2 of 5", Back and Continue, and nothing changes before the last step. Leaving asks first only if something was entered. |
| **Destructive confirmation** | A sheet with one sentence of consequence, for example "Deletes the database shop and its account. A safety copy is kept for 7 days." Cancel is the default. The destructive button is red, never the default, and enabled only when the typed name matches. The password comes last. |
| **Activity sheet** | Every write opens it: state, determinate progress when the count is known ("Part 4 of 9"), and the live log. "You can close this; the task continues." When it finishes, the result shows in place, followed by a toast. |
| **Undo** | After a restore, the result offers "Restore Safety Copy", which fills in the restore flow. The deployer printed the undo command; the UI turns it into an action. |
| **Choices over typing** | Engines as toggles, extensions as a checklist, the point in time picked on the timeline or in a date and time field limited to the restorable period. Allowed addresses can be picked from the team's Coolify servers ("Allow Servers") or typed. S3 settings can be filled in from an existing S3 storage ("Fill From S3 Storage"), which copies the values and links nothing. |
| **Validation as you type** | Debounced calls to the `check` endpoints, with messages at the field. No rules in the UI. |
| **Feedback in place** | Inline status and messages. No alert dialogs for routine results. |
| **Loading** | Cached data shows at once with "Updated 2 min ago" and refreshes in the background. A skeleton shows only when there is nothing cached. |
| **Secrets** | Password fields are never pre-filled; empty means "keep". Connection details are fetched when the sheet opens and dropped from state when it closes. Nothing goes to `localStorage` or into URLs. |

### 8.4 Writing

- **Capitalization.** Title-style for buttons, titles and menu items on these pages ("Create Project", "Back Up Now",
  "Restore Database"); sentence case for body text and help.
- **Labels say what happens, and an action keeps its name.** "Back Up Now" leads to "Backing up…" and then "Backed
  up 3 min ago".
- **Errors** say what went wrong and how to fix it, without apologizing. The deployer's messages are kept where they
  already do that.
- **Empty states invite the next step,** for example "No projects yet. Create one to get a database, an account and
  its connection details."
- **Glossary.** The names come from what people work with, not from how the system is built:

| System term | On screen |
| --- | --- |
| DB-GUARD, DOCKER-USER | Port guard |
| trusted sources | Allowed addresses |
| PITR, recovery window | Restore to a point in time; restorable period |
| run, item | Backup; part |
| safety run | Safety copy |
| repository `server` / `s3` | On this server / In S3 |
| module | Component (for example "Run MySQL Setup Again") |
| job | Task; the page is "Activity" |
| watchdog | Health checks |
| WAL archive, binary log | Change log (in help text only) |
| rotate | New password |
| stanza, manifest, restic, pgBackRest | Not shown |

### 8.5 Accessibility floor

The floor is WCAG 2.2 AA plus the skill's Lens 1. Failures block the milestone.

- **Contrast:** 4.5:1 for text, and 3:1 for large or bold text, in both themes. The UI gate records the measured
  ratios.
- **Control size:** at least 28×28 px, and 44×44 px at compact widths, with spacing between controls.
- **Keyboard:** everything works with the keyboard, and focus is always visible.
- **Status:** never conveyed by color alone; every status has an icon and a word.
- **Screen readers:**
  - `aria-live="polite"` announces task state changes, but not individual log lines;
  - tables use real table semantics, and turn into labelled lists when they collapse;
  - the recovery timeline has a text equivalent ("Restorable from 25 Nov 02:00 to now").
- **Zoom and motion:** pages work at 200% zoom and at 375 px wide, with reduced motion and increased contrast.

### 8.6 Layout at two widths

```
Regular (≥ 1024 px)                                   Compact (< 768 px)
┌ Database Host · db-01 ─────────── Healthy ┐        ┌ db-01 · Healthy ─────────┐
│ [notice: Backup key not saved  Review ›]  │        │ [notice: Backup key …  ›] │
│ Recovery ───────────────────────────────  │        │ Recovery                  │
│ MySQL   ▕████████████████████████▏ now    │        │ MySQL  7 days ▕██████▏    │
│ Postgres▕██████████████████▍███████▏ now  │        │ Postgres 7 d. ▕████▍█▏    │
│ Memory  Disk  Load  Uptime   │ Backups    │        │ Memory   Disk             │
│ 5.1/7.7 68/150 0.4  12 d     │ 3 h ago ✓  │        │ Load     Uptime           │
│ Capacity ▕sys▏mysql▏pg▏cache▏redis free▏  │        │ Backups  3 h ago ✓        │
│ Health checks (2 warnings) ›             │        │ Capacity ›  Health ›      │
└───────────────────────────────────────────┘        └───────────────────────────┘
```

### 8.7 Review gates

- **Before a page's milestone is done:**
  - an `apple-design` review loads the always-load pages (`accessibility`, `layout`, `typography`, `color`,
    `cross-platform.md`) and the pages for what is on screen (`sheets`, `modality`, `alerts`, `lists-and-tables`,
    `entering-data`, `feedback`, `loading`, `progress-indicators`, `writing`, `dark-mode`);
  - the review must have no Critical or High finding open;
  - the `ui-finish-gate-reviewer` must answer PASS.
- **Evidence.** The findings and the measured contrast ratios go into the milestone's notes.

### 8.8 Navigation

**Main nav: "Database Hosts".** It is gated by `/ui/database-hosts/nav` and leads to `/database-hosts`.

- The page is a table of hosts. Columns:
  - server name and address;
  - engines and versions;
  - state and open problems;
  - age of the last backup;
  - the next maintenance window.
- The empty state explains the feature and its requirements: a dedicated Ubuntu 24.04 server with root SSH, for example
  a Zenyx Cloud 8.
- "Make Database Host" starts the flow.

**Server menu: a group "Database Host".** It has two levels at most, as the HIG asks of sidebars.

- On an enrolled server it shows Overview, Databases, Backups, Firewall, Settings and Activity, under
  `/server/{uuid}/database-host/{sub}`.
- On an eligible server it offers "Make Database Host".
- On any other server it shows why the server is not eligible, with no action.

### 8.9 Pages

**Make Database Host** (a full page)

1. **Server.** Pick one of the eligible servers. The others are listed with the reason they are not eligible: they have
   resources, the proxy is running, the user is not root, the server is unreachable, or it runs coolify-rs.
2. **Check.** The agent is uploaded and preflight runs. Each check shows as passed, warning or failed, with the fix for
   failures. A failure blocks the next step. The checks:
   - operating system, architecture, systemd, KVM;
   - RAM, CPUs, disk and free space;
   - required tools and ports;
   - DNS, the S3 bucket and the clock.
3. **Configure.** A form in groups:

   | Group | Settings |
   | --- | --- |
   | Access | `PUBLIC_HOST`; allowed addresses for each engine, with "Allow Servers" |
   | Engines | MySQL on or off; PostgreSQL on or off, and its version |
   | Backups | On this server, in S3 (with "Fill From S3 Storage"), the schedule, the days to keep |
   | Alerts | Webhook and Telegram chat id |
   | Host | Timezone; SSH allowed CIDRs (coolify-rs's address is pre-filled and locked); fail2ban ignore list; swap |

   - The form starts from the server's profile, when there is one. On a Cloud 8 the recommendations of §4 are
     pre-selected.
   - All other keys are in a collapsed "Advanced" section.
   - Beside the form, the capacity plan for this server's hardware updates as you change settings.
4. **Review.** The plan shows what each component will do, with the warnings, for example "backups only on this
   server".
5. **Set Up.** One task runs the components in order, showing "Component 3 of 6 · MySQL" and the log.
6. **Backup Key.** It explains why the key matters and how to copy `/etc/coolify-dbhost/backup.key` to a password
   manager over SSH. "I Have Saved It" records that. The key is never shown in the UI (§15).

**Overview**

- **Notices**, on top, each with one action:
  - backups are off;
  - the backup key is not saved;
  - a reboot is required;
  - a restart is waiting for the maintenance window ("Apply Now");
  - the agent needs an update ("Update Agent");
  - the open problems from the health checks.
- **The recovery timeline.**
- **Figures:** memory, disk, load and uptime.
- **Engines:** version, health, and connections against the maximum.
- **Backups:**
  - on this server and in S3;
  - the last success and the last check;
  - whether the key is saved.
- **Capacity:** a stacked bar of the budget from §4, and how many more Redis fit.
- **Schedule:** each timer and its next run.
- **Containers.**
- **The health checks report.**

**Databases**

- **Table.** Columns: Project, Engine, Database, State, Size and Access.
  - "Show All Databases" also lists tenant databases, copies and databases that belong to no project.
  - Each row has Connection, Test, and a "…" menu.
- **New Project** (sheet).

  | Field | Behaviour |
  | --- | --- |
  | Name | Checked as you type. Shows the database and user names that will result (dashes become underscores). |
  | Engines | Toggles |
  | MySQL tenant prefix | Optional; MySQL only |
  | PostgreSQL extensions | A checklist of the 11, and the connection limit |
  | Redis | The memory limit, with "N more fit", and cache-only |

- **Connection** (sheet, admins only).
  - The public endpoint first, because applications run on other servers.
  - The internal values next, each with a copy button, and the `connection.env` block.
  - A download of the CA certificate.
  - The audit records that the details were viewed.
- **Test.** Runs as a task. The result lists each check, the positive path and every denial, as passed or failed.
- **The "…" menu:**

  | Action | Behaviour |
  | --- | --- |
  | New Password | Confirmed by typing the project name |
  | Memory Limit | Redis only. Refused while more than 60% of the new limit is in use; the current use is shown. |
  | Outside Access | For Redis: open a port for given addresses, or close it. For MySQL and PostgreSQL: a link to the Firewall settings, because those apply to the whole server. |
  | Export | Runs as a task; the file is offered for download when it finishes |
  | Import | Upload the file, pick the engine, type the name; says a safety copy is taken first. Reuses the upload handling of the database import page (`DatabaseImport.svelte`). |
  | Delete | For MySQL, an "Also Delete the Databases" toggle. For PostgreSQL and Redis, says plainly that the data goes. Confirmed by the typed name and the password, and mentions the safety copy. |

**Backups**

- The recovery timeline, large, for each engine and repository.
- "Restore to a Point in Time" starts the restore flow with the time already chosen.
- Actions: "Back Up Now" and "Check and Test-Restore".
- Backups table:
  - columns: time, state (complete, partial or safety copy), parts, and where it is stored (on this server, in S3);
  - selecting a row shows its parts and errors, each part with "Restore".

**Restore** (a full page)

1. **What:** the part.
2. **From:** a backup, or a point in time picked on the timeline.
3. **Into:** replace it, or restore into a copy with a new name. A MySQL database can be rolled forward to a time; a
   restore of the whole MySQL server can include the accounts.
4. **Review:**
   - what will be replaced;
   - that a safety copy is taken first;
   - how long the restore may take;
   - how to undo it.
5. **Confirm:** type the part's name and enter the password.

Then the activity sheet opens, and "Restore Safety Copy" is offered when it finishes.

**Firewall**

- **Port guard status:** for IPv4 and IPv6, and whether it is first in line.
- **Who may reach what:**
  - the allowed addresses of each engine;
  - each project's Redis port;
  - custom rules.
- Changing the allowed addresses of the engines happens in Settings.
- Custom rules can be added and removed: "Add Rule", which runs `firewall allow`, and Delete. An address must be at
  least /8 for IPv4 and /16 for IPv6.

**Settings**

- **Layout.** Grouped like the configuration step of the wizard.
- **Editable keys.** Only the allowlist of Appendix C. The other keys are shown read-only, with a note that they are
  fixed after setup.
- **Secrets.** A secret shows "Set — leave empty to keep", and a "Remove" action.
- **Before saving**, `settings/check` shows which components will run again, and whether a restart waits for the
  maintenance window or can be applied now.
- **"Run Setup Again"** for each component, with "Apply Now".

**Recover** (a full page, on a new eligible server)

1. Enter the S3 settings and paste the backup key. The key is sent to the host once and never stored by coolify-rs.
2. Pick a backup from the list in S3.
3. Review and confirm.
4. The task runs `deploy recover`.

**Activity**

- **List:** task, who started it, start time, duration and state, with filters.
- **Task page:**
  - the log, with follow, copy and download;
  - the undo action for a restore.

**Moving data from a database-deployer server** (documentation, not a feature)

1. On the old server, export each project with `db-project export`.
2. Create the projects on the new host.
3. Import the files through "Import".

`docs/DATABASE_HOSTS.md` describes the order and the downtime per project.

---

## 9. Security

**Carried over unchanged.** Each item has a test (Appendix B).

- **Encryption in transit:**
  - TLS is required on every engine;
  - MySQL accounts `REQUIRE SSL`, PostgreSQL uses `hostssl`, and Redis has ACLs.
- **Isolation between projects:** proved by the project test suites.
- **Names and sources:**
  - reserved names are refused;
  - allowed addresses are at least /8 for IPv4 and /16 for IPv6.
- **Firewall:**
  - the port guard drops by default;
  - a firewall rule is in place before its port is published.
- **Destructive actions:**
  - confirmed by typing the name;
  - a safety copy is taken before anything is replaced;
  - a repository that holds another server's backups is refused.
- **Secrets:**
  - they are generated on the host;
  - settings never send them back;
  - passwords are set with `log_statement` off.
- **Restores:**
  - they load as the project's role or as `deployer_restore`, never as the superuser;
  - the globals restore refuses SUPERUSER, REPLICATION and BYPASSRLS.

**New in coolify-rs.**

- **No shell from a request.**
  - The `rpc` script is fixed, and the request travels in a base64 heredoc (D7).
  - The agent spawns every tool with an argument array.
  - A unit test proves that no request byte can become shell syntax.
- **Agent integrity.**
  - The agent is built in CI, and its hash is compiled into coolify-rs.
  - The hash is checked after every upload and on every connection (`agent_info`).
  - The file is owned by root with mode 0755.
  - The host key is pinned in enforce mode (ADR 0009).
- **Secrets.**
  - Secrets are never in coolify-rs's database or logs.
  - Types that hold a secret don't derive `Debug` and are zeroized, like `PrivateKey`.
  - Job logs are redacted on the host.
  - Connection details are sent with `Cache-Control: no-store`, to admins only, and every view is audited.
- **Authorization.**
  - The team comes from the host's server.
  - Writes need an admin or owner.
  - Destructive actions need the password.
  - Every write gets an audit row.
- **SSH hardening** has the lockout guard (§6.6).
- **Exports and imports.**
  - They are streamed and capped in size, like the 10 GiB `MAX_BYTES` of the database import
    (`crates/coolify-jobs/src/databases/import.rs`).
  - Export file names match the agent's pattern, and the agent resolves the path (D7).
- **The host is untrusted input** for coolify-rs, so every answer is parsed with limits.
- **`SECURITY_MODEL.md` gets a new section** on the agent's trust boundary:
  - the agent is root on the host;
  - the host trusts coolify-rs's key;
  - coolify-rs treats the host's answers as untrusted.

---

## 10. Coolify on a database host

Coolify does several things to every server. Each one below is checked in M0 and handled.

| Coolify behaviour | Handling |
| --- | --- |
| **Proxy.** Upstream starts Traefik or Caddy on 80/443 unless the proxy type is none. | Enrollment requires none. coolify-rs refuses to start a proxy on an enrolled host, even with the flag off (D2). |
| **Docker install.** It writes `daemon.json` only if the file is missing, and keeps a `.coolify` copy (`server_ops/install.rs` l.204-208). The `harden` module writes the deployer's `daemon.json` (live-restore, address pools, log options). | Verify that a later Coolify validation does not rewrite it. If it does, validation skips this step on enrolled hosts. |
| **Docker cleanup** (`server_ops/cleanup.rs`). `docker image prune -f` removes dangling images only, and the helper-image cleanup matches only Coolify's repositories. `docker volume prune -af` and `docker network prune -f` run when they are enabled. | The host uses bind mounts and the `databases` network. Enrollment turns the server's volume and network prune options off. |
| **Server validation.** "Validate Server" runs install steps. | It must not undo `harden` (sysctl, swap, ufw). Verify. |
| **Coolify's server CA** (`server_ops/certificate.rs`). | Not used. A database host has its own CA, RSA 4096 as in the deployer. |
| **Sentinel, metrics, status checks, terminal.** | Harmless; they stay on. The terminal reaches the agent's commands for emergencies. |
| **Resource placement.** | Refused (D3). |
| **Server delete and transfer.** | Refused while the server is enrolled. |

---

## 11. Operational qualities

| Quality | Target |
| --- | --- |
| **Speed** | Pages render from the cache within 200 ms. A read that reaches the host answers within 45 s. A write answers within 2 s with its task. |
| **Reliability** | The host does all its scheduled work without coolify-rs. A coolify-rs restart loses no task (§7.2). An unreachable host shows as degraded with its last known state. |
| **Connections** | One SSH connection a minute for the overview, one stream for each followed task, one connection for each read a page asks for. |
| **Observability** | coolify-rs logs each call to the tracing target `dbhost`, with the operation name, the host, the duration and the outcome. It never logs scripts, requests or answers. The host keeps its journal and task logs for 14 days. |
| **Footprint on the host** | One static binary of about 10 MB, no daemon, the deployer's timers. |

---

## 12. Testing

The deployer is the reference implementation here, as upstream Coolify is for the rest of coolify-rs.

**1. Golden files.**

- `compat/dbhost/regen-golden.sh` runs the deployer's generators at the pinned revision:
  - `generate-mycnf.sh`;
  - `generate-pgconf.sh`, plain and with `--pgbackrest`;
  - `capacity-plan.sh --json`;
  - the Redis, provisioning-SQL and Compose renderings.
- It runs them in an Ubuntu 24.04 container with no network, from a copy that has no `.env`.
- It applies the name map (§6.6) to the outputs.
- It runs them over a matrix of machines (`DD_TOTAL_RAM_MB`, `DD_CPU_COUNT`, `DD_DISK_GB`):
  - RAM: 2, 4, 7923 MB (the Cloud 8), 16, 32 and 64 GB;
  - CPUs: 1, 2, 4, 8 and 16;
  - disk: 40, 150 and 640 GB.
- It also covers configuration fixtures: both engines, one engine, backups on the server, in S3, and so on.
- The Rust renderers must match byte for byte.
- The golden files are generated, never edited by hand.

**2. The reference profile.**

- `crates/coolify-dbhost/tests/profiles.rs` reads every `deploy/*/profile.toml`, computes the plan, and compares it with
  the profile's expected values.
- On the Cloud 8 it also checks the deployer's rule: at least four Redis fit, and more than 1000 MB are left.

**3. Validation table.** Every rule of `validate_config` and of `console-runner.py` becomes accept and reject cases.
The key renames of §6.6 apply. As far as possible, the expected answers come from running the deployer's
`validate_config` on the fixtures.

**4. Algorithms.**

- `retention_drop_ids` and the free-space order are compared with the deployer's `jq` over generated manifests.
- The restorable periods, the sizing clamps and the name rules have their own cases.
- Alert payloads are compared byte for byte: Discord, Telegram, Slack and generic, with the cut at 1800 characters.

**5. Protocol.**

- Every action and its checks, compared with `console-runner.py` and its tests (`tests/console_test.py`, the runner
  cases).
- The heredoc proof of D7.
- A mismatched agent hash leads to `agent_mismatch`.

**6. API tests.**

- With the feature off: every route answers 404, and the schema is not created.
- With hosts enrolled and the feature off, the guards still refuse.
- The guards: member against admin, CSRF (419), team scope.
- Validation errors answer 422.
- Jobs are created.
- A fake agent transport (a trait) lets the handlers be tested without SSH.

**7. Agent lab** (Linux and Docker).

- The deployer's `tests/integration/lab.sh` approach in `compat/dbhost/lab/`: Docker-in-Docker, with stubs for
  `systemctl`, `ufw` and `journalctl`.
- The scenarios and assertions of `lab.sh` and `postgresql.sh` are ported with the name map, and must pass against the
  agent.
- `examples/xsolux/contract.sh` runs unchanged as the tenant contract. It needs only the kept names of D8.
- The lab runs only when `COOLIFY_RS_TEST_DBHOST=1` is set, like the live SSH tests.

**8. End to end through coolify-rs.**

- The lab is exposed over SSH, as `compat/testing-host` is.
- coolify-rs enrolls it, then:
  - creates projects of every engine and runs their tests;
  - backs up, restores to a point in time, and restores;
  - exports and imports;
  - changes settings and updates the agent.
- coolify-rs is restarted in the middle of a restore. The task must finish and be followed again.

**9. The reference server before release.**

- A real Zenyx Cloud 8, or a KVM VM with the same size, is set up from the UI. It covers the parts the lab stubs:
  - the port guard at boot: after a reboot, a database port must be closed before Docker publishes it;
  - ufw, and sshd hardening with the lockout guard;
  - fail2ban, swap and sysctl;
  - systemd timers;
  - reboot-required.
- The checklist lives in `deploy/zenyx-cloud-8/README.md`.

**10. UI.**

- `npm run check` and `npm run build` pass.
- The gates of §8.7 pass: the `apple-design` review with nothing Critical or High open, and the ui-finish-gate PASS.

**11. The gate.** `./scripts/test.sh` with the pinned toolchain, reported with real counts, saying whether the live SSH
tests and the dbhost lab ran.

---

## 13. Documentation

| Document | Change |
| --- | --- |
| `docs/decisions/0016-database-hosts.md` | New. D1 to D12, the parity statement, the agent's trust boundary, and why this is not a plugin. |
| `docs/DATABASE_HOSTS.md` | New user guide: requirements, making a database host, projects, connecting, backups and the key, restores, the firewall, alerts, maintenance, recovery, removal, and moving data from a database-deployer server. |
| `deploy/README.md`, `deploy/zenyx-cloud-8/` | The reference server's runbook and profile (§4). |
| `docs/FEATURE_INVENTORY.md` | A "coolify-rs only" section. |
| `docs/KNOWN_LIMITATIONS.md` | Resources and proxies cannot be placed on database hosts; enrolled servers get an extra binary and timers; root SSH only; the guards apply even with the feature off. |
| `docs/SECURITY_MODEL.md` | The agent section. |
| `docs/PROJECT_STATE.md` | The status of each milestone. |
| `docs/DATABASE_COMPATIBILITY.md` | The `coolify_rs_dbhosts` schema, and a note on handing the database back. |
| `docs/releases/v1.0.0.md` | A "Database hosts" section (D12). |
| `compat/dbhost/mapping.toml` | Every deployer function and command, the Rust item that implements it, and its status, like `compat/mapping/registry.toml`. |
| `compat/dbhost/name-map.toml` | The renames of §6.6. |

---

## 14. Milestones

Every milestone:

- ships behind the flag;
- passes `./scripts/test.sh`;
- adds its docs;
- passes the design gates of §8.7 for the pages it adds.

**M0: Foundation** (the ADR first). Size: large.

- ADR 0016 is accepted.
- The flag, the schema and the crate skeletons.
- The agent:
  - built for both musl targets;
  - uploaded, with the hash checked;
  - answers `agent_info` and `preflight`.
- Jobs:
  - on the host: `systemd-run`, the log, `follow`, `status` and `list`;
  - in coolify-rs: job records, following and reconciliation after a restart.
- The Activity page.
- The nav and menu gating, the eligibility checks, and the placement, proxy and delete guards.
- The §10 Coolify interactions, checked on a lab host.
- Done when: a lab host is enrolled up to "agent installed", preflight runs from the UI with its log, and a restart of
  coolify-rs in the middle of a task loses nothing.

**M1: Configuration, hardening and firewall.** Size: large.

- The configuration model with the renamed keys, defaults, sizing and validation, with golden and table tests.
- The capacity plan.
- `deploy/zenyx-cloud-8/profile.toml` checked by `profiles.rs`.
- Module `preflight`.
- Module `harden`:
  - the Docker daemon, ufw and fail2ban;
  - the port guard, with its boot unit;
  - sshd, with the lockout guard;
  - sysctl, swap, THP, earlyoom, telemetry, time, unattended upgrades and journald.
- Pages:
  - Make Database Host steps 1 to 5, with the engines off;
  - Settings, read and write;
  - Firewall;
  - an Overview skeleton with capacity.
- Done when: a Cloud 8-sized VM is hardened from the UI, the reboot test passes, and coolify-rs can still connect.

**M2: Managed MySQL and projects.** Size: medium.

- Module `mysql`:
  - the mysql-tools image and TLS;
  - `my.cnf`, golden-tested, including the Cloud 8 values of §4;
  - provisioning, the procedures and the `managed` schema;
  - the system accounts.
- Projects for MySQL:
  - create, including tenants;
  - the list with all databases, and show;
  - the test suite;
  - new password.
- Pages:
  - Databases;
  - New Project;
  - Connection;
  - Test and New Password.
- Done when: the MySQL scenarios of the lab pass against the agent, and so does the tenant contract.

**M3: PostgreSQL and Redis.** Size: large.

- Module `postgresql`:
  - the image build with pgBackRest and pgvector;
  - `postgresql.conf`, golden-tested, and `pg_hba`;
  - provisioning;
  - refusing a version change on existing data.
- PostgreSQL projects:
  - extensions and connection limits;
  - the denials of the test suite;
  - the drop through the recursive CTE.
- Module `redis`:
  - the configuration, ACLs and TLS;
  - the memory limit, with the 60% rule and rollback;
  - opening and closing ports, from 26379;
  - the test denials.
- The "…" menu, except delete and export.
- Done when: the PostgreSQL scenarios (without restores to a point in time) and the Redis scenarios of the lab pass.

**M4: Backups.** Size: large.

- The restic image, the key and the repositories, with the owner check.
- A backup run:
  - every part;
  - manifest format 3;
  - partial runs and safety copies;
  - the copy to S3.
- Retention and free space.
- Check:
  - the share of `restic check`;
  - the test restore;
  - `pgbackrest check` and a test restore to a point in time.
- pgBackRest archiving:
  - the stanza;
  - `repo1` and `repo2`;
  - async archiving and the queue maximum.
- The timers.
- The Backups page, with the recovery timeline.
- The backup key step and notice.
- Project delete with its safety copy.
- Done when: backup and check pass in the lab, retention matches the deployer, and a delete leaves a safety copy that
  can be restored.

**M5: Restore, point in time, export and import.** Size: large.

- Restore, complete:
  - every kind of part;
  - from a backup, to a point in time, into a copy, with accounts, everything, or from a file;
  - safety copies and the undo action.
- The restorable periods, and both point-in-time paths.
- Export and import, with the download through `export_read`.
- The Restore page and "Restore Safety Copy".
- Done when: the lab's restore scenarios pass, including a coolify-rs restart in the middle of a restore.

**M6: Health checks, alerts and maintenance.** Size: medium.

- Health checks:
  - every check and threshold;
  - the alert state, reminders and recovery messages;
  - the disk actions at 80% and 92%.
- Alert payloads.
- Module `monitoring`.
- Maintenance: the window's steps, guarded restarts and cleanup.
- On the Overview page:
  - notices and the health checks report;
  - "Apply Now" for a waiting restart;
  - the test alert.
- Done when: failures caused on purpose in the lab raise alerts and resolve them, and maintenance restarts only when the
  guards allow it.

**M7: Recovery and removal.** Size: medium.

- Recover onto a new server from S3.
- Update the agent: "Update Agent" when the hash differs.
- Remove a host: coolify-rs stops managing it. Containers and data stay, and the user chooses whether the timers and the
  agent stay too.
- The guide for moving data from a database-deployer server.
- Done when: a fresh Cloud 8-sized VM is recovered from S3, and removal leaves a host whose databases still answer.

**M8: Release on the reference server.** Size: small.

- The reference-server checklist (§12, item 9) on a Zenyx Cloud 8.
- A security review (`/security-review`).
- The docs, complete.
- The design gates on every page.
- The "Database hosts" section in `docs/releases/v1.0.0.md`.
- A repository-wide check that nothing refers to `PLAN.md`, then the file is deleted (Rules for the implementation).
- **No version change, and no tag or release.** Those start only when the user asks (AGENTS.md).

---

## 15. Product decisions

Confirmed on 2026-12-02. Changing one of them means changing this plan and ADR 0016. Items 7, 8, 11, 12 and 13 were
added or changed in the revision of the same day (Appendix D).

1. **An agent on the host.** The Rust agent of D4.
2. **Dedicated servers.** Yes (D3).
3. **Showing the backup key in the UI.** No. The UI explains how to copy it and offers "I Have Saved It".
4. **Alerts in Coolify's notification channels.** Later, as an option after M6. The host's webhook stays the main path,
   because it works without coolify-rs.
5. **A REST API.** Not now: only the UI's endpoints. A later one would sit under a coolify-rs prefix with its own
   abilities.
6. **Who may enroll.** The admins and owners of the server's team.
7. **Agent updates.** Manual, through "Update Agent". Builds are told apart by their hash, and there is no compatibility
   window (D11, D12).
8. **database-deployer servers.** Not adopted. Their data moves with export and import (§8.9). This replaces the earlier
   item "remove the old console after adoption".
9. **Non-root SSH users.** Not supported (D7).
10. **Audit rows in Coolify's `audit_events`.** No; the own `audit` table only.
11. **Version.** 1.0.0 for everything, with no bump (D12).
12. **Design.** Apple's Human Interface Guidelines through the `apple-design` skill, with the recovery timeline as the
    signature element (§8).
13. **Reference server.** Zenyx Cloud 8, with its profile in `deploy/zenyx-cloud-8/` (§4).

---

## 16. Risks

| Risk | Mitigation |
| --- | --- |
| **Size.** About 11,000 lines of Bash and Python with many edge cases. | Golden and differential tests from the first day, and every milestone usable on its own. |
| **Drift.** The deployer keeps changing. | Port the pinned `a917bde`. Each later change is a tracked item in `compat/dbhost/mapping.toml`. |
| **The name map.** It could miss a name, and leave an output that differs from the deployer's. | One table (`name-map.toml`) used by the code, the assets and the golden generator, plus a test that greps the assets for `database-deployer`. |
| **No adoption.** `db.devsolux.com` moves by export and import, with downtime for each project. | The moving guide in `docs/DATABASE_HOSTS.md`. Projects move one at a time, and the old server keeps running until the last one has moved. |
| **Lockout.** Hardening goes over the only SSH path. | The lockout guard (§6.6) and the reference-server test. |
| **Coolify's own jobs** on the host. | §10, checked in M0. |
| **Cross-compiling.** The musl targets need a Linux container on macOS. | CI builds both targets. |
| **Lab fidelity.** Docker-in-Docker stubs systemd and ufw. | The reference-server checklist covers the rest. |
| **Design drift.** The new pages could look foreign inside coolify-rs's chrome. | The app's tokens and components only (§8.2), and the design gates of §8.7. |

---

## Appendix A: traceability

| database-deployer | coolify-rs | Milestone |
| --- | --- | --- |
| `.env.example`, `lib/common.sh` (configuration, defaults, sizing, validation, names) | `coolify-dbhost::{config, sizing, validate, names}` | M1 |
| `lib/common.sh` (TLS, alerts, locks, templates, `write_if_changed`, `ensure_secret_file`, `wait_for_quiet`) | agent `{tls, alert, lock, files, quiet}` | M1–M6 |
| `scripts/capacity-plan.sh` | `coolify-dbhost::capacity` | M1 |
| `scripts/00-preflight-check.sh` | agent `preflight` (including the S3 SigV4 check with curl) | M1 |
| `scripts/01-server-hardening.sh`, `config/*` | agent module `harden`, plus embedded assets | M1 |
| `bin/db-firewall.sh`, `systemd/db-firewall.service` | agent `firewall`, plus the firewall rule set in `coolify-dbhost` | M1 |
| `scripts/generate-mycnf.sh` | `coolify-dbhost::render::mycnf` | M2 |
| `scripts/02-managed-mysql.sh`, `lib/mysql.sh`, `compose/mysql/*` | agent module `mysql`, `coolify-dbhost::mysql` (SQL) | M2 |
| `bin/db-project.sh` | agent `project` | M2, M3, M5 |
| `scripts/generate-pgconf.sh`, `lib/postgresql.sh`, `compose/postgresql/*` | agent module `postgresql`, `coolify-dbhost::render::{pgconf, pg_hba, pgbackrest}` | M3, M4, M5 |
| `scripts/04-redis.sh`, `lib/redis.sh`, `compose/redis/*` | agent module `redis`, `coolify-dbhost::render::redis` | M3 |
| `scripts/05-backups.sh`, `lib/backup.sh`, `bin/db-backup.sh`, the backup units | agent `backup`, `coolify-dbhost::{manifest, retention}` | M4 |
| `bin/db-restore.sh` | agent `restore` | M5 |
| `scripts/06-monitoring.sh`, `bin/db-watchdog.sh`, `bin/db-alert.sh`, the journald configuration | agent `watchdog`, `alert`, `coolify-dbhost::alert` (payloads) | M6 |
| `bin/db-maintenance.sh` | agent `maintenance` | M6 |
| `deploy.sh` (`status`, `plan`, `recover`) | agent `deploy`, plus enrollment and recovery in coolify-rs | M0, M7 |
| `console/server.py`, `console/static/*` | coolify-rs auth, `ui_database_hosts`, and the Svelte pages | M0–M6 |
| `bin/console-runner.py` | the protocol and request checks in `coolify-dbhost`, and agent `rpc` | M0–M6 |
| `bin/db-console.py`, `scripts/07-console.sh`, `compose/console/*` | not ported | — |
| `.env.prod` handling, `deploy.sh`'s checkout layout | not ported (D11) | — |
| `examples/xsolux/contract.sh` | run unchanged in the lab as the tenant contract | M2 |
| `tests/console_test.py` (runner cases) | the protocol tests | M0–M6 |
| `tests/integration/*.sh` | ported to the lab with the name map | M2–M5 |
| `tests/run-static-checks.sh` (the Cloud 8 capacity rule) | `profiles.rs` | M1 |
| `README.md` "Capacity of a Cloud 8", `INSTALL.md` | `deploy/zenyx-cloud-8/`, `docs/DATABASE_HOSTS.md` | M1, M8 |

---

## Appendix B: behaviour inventory (acceptance checklist)

Each line becomes at least one test. The deployer file named is the specification; names follow §6.6.

**Configuration** (`lib/common.sh`, `.env.example`)

- **Parsing.** `host.env` is parsed, never sourced. An unknown key is refused.
- **Defaults** are exactly those of `apply_defaults`, after the renames.
- **Sizing:**

  | Value | Rule | Cloud 8 |
  | --- | --- | --- |
  | MySQL buffer pool | 25% of RAM, or 30% from 12 GB, with both engines; 50% with MySQL alone | 1920 MB |
  | PostgreSQL `shared_buffers` | 15% of RAM, or 20% from 12 GB; 25% alone | 1188 MB |
  | `MYSQL_EXPECTED_DATABASES` | clamp(RAM/120, 20, 400) | 66 |
  | `REDIS_MEMORY_MB` | clamp(((RAM/32+63)/64)·64, 128, 2048) | 256 |
  | Swap | clamp(RAM/4, 1024, 4096) | 1980 MB |
  | `BACKUP_SERVER_DAYS` (auto) | 7 with S3, 14 without | |

- **Validation:**
  - a source is IPv4 or IPv6, at least /8 for IPv4 and /16 for IPv6;
  - the host-name pattern;
  - allowed addresses need `PUBLIC_HOST`;
  - the three public ports differ and are at most 65000;
  - the three S3 values are set together or not at all, and enabled S3 needs them;
  - `BACKUP_S3_DAYS` ≥ `BACKUP_SERVER_DAYS` when both are on;
  - the bucket pattern;
  - the endpoint is an https URL without a path, and the STRATO website URL is refused;
  - booleans are exactly `true` or `false`.
- **Project names:**
  - the pattern `^[a-z][a-z0-9]{1,15}(-[a-z0-9]{1,15}){0,2}$`, at most 24 characters;
  - not in `RESERVED_NAMES`;
  - a dash becomes an underscore in database and user names.

**`my.cnf`** (`generate-mycnf.sh`). Golden-tested; the Cloud 8 values are in §4.

- **Buffer pool:** at most 80% of RAM, at least 256 MB. It is aligned to 128 MB times the number of instances. The
  instances are a power of two, at most the smallest of pool/1 GB, the CPU count and 16, and 1 below 1 GB.
- **Connections:** 20 per GB, or 14 with PostgreSQL, clamped to 100–2000.
- **Calculated values:**
  - the table and definition caches, and the handler cap;
  - `open_files`;
  - the redo log: clamp(pool/2, 256, 8192);
  - `temptable_max_ram`, the thread cache and the purge threads (by CPU count);
  - the digests;
  - `performance_schema` off below 12 GB;
  - the log buffer, 16 or 64 MB.
- **Fixed settings:** the admin port 33062, `require_secure_transport`, TLS 1.2 and 1.3, the binary log, and the slow log
  at 1 s.

**`postgresql.conf`** (`pg_conf`). Golden-tested; the Cloud 8 values are in §4.

- **Calculated values:**

  | Value | Rule |
  | --- | --- |
  | `max_connections` | clamp(RAM/1024·25, 100, 400) |
  | `work_mem` | clamp((RAM − shared)/4/connections, 4, 64) |
  | `maintenance_work_mem` | clamp(RAM/32, 64, 1024) |
  | `max_wal_size` | clamp(disk/50, 1, 8) GB |
  | Parallel workers | clamp(CPUs/2, 1, 4) |
  | `effective_cache_size` | 45% of RAM, or 70% without MySQL |

- **Fixed settings:**
  - `ssl` on, with TLS 1.2 at least, and scram;
  - `idle_in_transaction_session_timeout` 10 min;
  - `jit` off, `wal_compression` zstd, `hot_standby` off;
  - `archive_mode` on, and `archive_command` set to pgBackRest, or `/bin/true` without backups;
  - `pg_stat_statements`.

**MySQL** (`lib/mysql.sh`, `compose/mysql/*`)

- **Registry:** `project.conf`, `password` (48 hex characters), `connection.env` and `.applied`.
- **Accounts and grants:**
  - accounts are `REQUIRE SSL`;
  - the account gets `TENANT_PRIVILEGES` on its database and on `prefix%`;
  - the same grant goes to `deployer_accounts@localhost` `WITH GRANT OPTION`.
- **The `managed` schema:**
  - tables `cluster_settings`, `firewall_rules`, `projects` and `accounts`, and the view `cluster`;
  - the procedures `check_request`, `create_account`, `grant_rights`, `revoke_rights` and `drop_account`, with
    `DEFINER deployer_accounts@localhost` and `SQL SECURITY DEFINER`;
  - `rights_list`: data, read or all.
- **System accounts:** on 127.0.0.1 and the admin port, and left out of account dumps.
- **`connection.env` keys,** including the tenant and public variants. The CA path follows the name map.
- **The test suite** expects the error codes 1044, 1045, 1142, 1227, 1370, 1410, 1644, 3118 and 3159.

**PostgreSQL** (`lib/postgresql.sh`)

- **The image:** `postgres:VERSION`, with pgBackRest and pgvector.
- **`pg_hba` rules:**
  - local postgres uses peer;
  - hostssl postgres is rejected;
  - hostssl for every other user uses scram-sha-256;
  - hostnossl is rejected.
- **Provisioning revokes** what PUBLIC may do.
- **Extensions:** the list of 11.
- **The project role:**
  - its attributes and connection limit;
  - it owns the database, which has `REVOKE ALL FROM PUBLIC`;
  - its password is set with `log_statement` none.
- **`DATABASE_URL`** uses `verify-full`.
- **The denials** of `pg_test_project`.
- **The drop sequence:** the role's databases, then `DROP OWNED` in every database, then the roles found by the
  recursive CTE.
- **A version change on existing data is refused.**

**Redis** (`lib/redis.sh`)

- **The configuration:**
  - port 6379 and tls-port 6380;
  - `maxmemory` at 70% of the limit;
  - the ACL users `default` and `deployer`, stored as SHA-256 hashes only;
  - durable mode (noeviction, AOF every second) or cache mode (allkeys-lru, no persistence).
- **The container:** read-only, `mem_limit` equal to `memswap_limit`, user 999, and the labels.
- **Operations:**
  - the memory limit is refused above 60% and rolled back if the start fails;
  - opening a port takes the first free one from 26379, and writes the firewall rule before it publishes the port;
  - closing, delete and save.
- **The test denials.**

**TLS** (`lib/common.sh`)

- **The CA:** RSA 4096, 10 years, pathlen 0.
- **Server certificates:** RSA 3072, 825 days. The SAN holds the container name, localhost, 127.0.0.1, ::1 and
  `PUBLIC_HOST`.
- **Reissue:** within 45 days of expiry, or when verification fails.
- **Warnings:**
  - the health checks warn below 21 days;
  - `check_ca` warns within a year.

**Firewall** (`bin/db-firewall.sh`)

- `DB-GUARD` sits first in `DOCKER-USER`, for IPv4 and IPv6.
- It RETURNs traffic that is established, or comes from lo, docker0, br-+ or a trusted interface.
- It matches `--ctstate DNAT --ctorigdstport` and drops the rest.
- The ports limited to sources.
- The custom rules file format: `port proto source`.
- It runs at boot, before Docker.
- With no console, nothing is open to everyone.

**Backups** (`lib/backup.sh`, `bin/db-backup.sh`)

- **restic:** version 0.20.0, as a local image.
- **Key and tags:** the key is 64 hex characters, and runs are tagged `run:` and `server:`.
- **The parts of a run:**
  - files;
  - `managed-mysql/full` and `managed-mysql/accounts`;
  - each `managed-postgresql/DB` and `managed-postgresql/globals`;
  - each `redis/NAME`.
- **Manifest format 3:** complete, partial or safety. No other format is read.
- **Repositories:**
  - the primary repository rule, and `restic copy` to S3;
  - the owner check refuses another server's repository.
- **Retention:**
  - every run of the last 48 hours;
  - the newest complete run of each day, up to the configured days;
  - safety copies up to the configured days;
  - applied only after a complete and synced run.
- **Free space:** safety copies go first, then the oldest runs; 1 run is kept with S3, 3 without.
- **Check:**
  - `restic check` reads a seventh of the data each week on the server, 2% in S3;
  - a random test restore;
  - `pgbackrest check`, and a test restore to 10 minutes ago.
- **State files:** `backup-last-success` and `backup-last-verified`.

**pgBackRest** (`lib/postgresql.sh`)

- **Repositories:**
  - the stanza is `main`;
  - `repo1` is the server and `repo2` is S3;
  - encrypted with aes-256-cbc;
  - retention by time.
- **Archiving:**
  - asynchronous;
  - the queue maximum is 5% of the disk, between 1 and 16 GB.
- **Backups:** a full backup on the configured weekday or when the repository has none, otherwise a differential one.
- **Refusals:** a foreign system id is refused.
- **Archive health** warns at 80% of the queue, or when WAL was dropped.

**Restore** (`bin/db-restore.sh`)

- **The forms:** every kind of part and option.
- **Safety:**
  - a safety copy comes first;
  - MySQL loads as `deployer_restore`, which gets the database only during the restore;
  - the dump's sections are checked against the manifest;
  - PostgreSQL loads into `dd_restore_xxxx` and is renamed only on success;
  - Redis is restored into `data.restore` and swapped in on success.
- **Point in time:**
  - MySQL replays the binary log with `mysqlbinlog --start-position --stop-datetime --rewrite-db`;
  - a PostgreSQL restore to a point in time runs in a scratch container with `--db-include`, and exit code 80 means a
    full restore;
  - a whole-cluster restore runs in place, keeps `data.before-STAMP`, and rolls back on failure.
- **Undo commands** are produced, and offered as an action (§8.3).
- **`confirm_exact`.**

**Health checks** (`bin/db-watchdog.sh`)

- **Checks:**
  - firewall, ufw and docker;
  - containers, which are skipped during the maintenance window;
  - restart loops, memory and OOM kills;
  - MySQL and PostgreSQL: queries and connections, and for PostgreSQL the WAL archive's age and queue;
  - Redis memory;
  - backups that are off or too old;
  - paused containers;
  - disk, other mounts and inodes;
  - server certificates (the console certificate check is not ported);
  - timers;
  - the backup key copy;
  - a reboot required for 7 days.
- **Alert state:** a file per alert, holding "count sent title", with thresholds, reminders and recovery messages.
- **Disk actions:**
  - at 80%, cleanup and free space;
  - at 92%, purge binary logs older than 24 hours, if a fresh backup exists.

**Maintenance** (`bin/db-maintenance.sh`)

- **The steps of the window:**
  - certificates;
  - MySQL: `mysqlcheck`, binary-log purge, slow-log rotation, patch image, restart;
  - PostgreSQL: `pgbackrest check`, image pull and rebuild, restart;
  - Redis: pull and recreate;
  - `check_ca`;
  - cleanup.
- **Guarded restarts:** no restart after earlier problems or without a fresh backup, and only after waiting up to
  15 minutes for long transactions (`wait_for_quiet`, 30 s).
- **Cleanup:**
  - unused images and containers;
  - the journal;
  - exports older than 7 days;
  - `data.before` copies older than 7 days;
  - task logs older than 14 days (new, §6.6).
- **Modes:** `--certificates` and `--cleanup-only`.

**Alerts** (`send_alert`)

- **Severities:** critical, warning, recovered and info.
- **Payload shapes:**

  | Target | Payload |
  | --- | --- |
  | Discord | `{content, allowed_mentions: {parse: []}}` |
  | Telegram | `{chat_id, text, disable_web_page_preview}` |
  | Slack | `{text}` |
  | Generic | `{severity, host, title, body, text}` |

- **Delivery:** the text is cut at 1800 characters, and the URL reaches curl through a config on stdin.

**Tasks and settings** (`console/server.py`, `bin/console-runner.py`)

- **Tasks:**
  - a write is answered with a task id;
  - the log keeps its last 200 KB;
  - tasks are kept for 14 days;
  - reads time out after 45 s.
- **Settings:**
  - only the allowlist can be written (Appendix C);
  - the secrets are never sent back;
  - a candidate file is checked with `validate_config` and `systemd-analyze calendar`;
  - `host.env.previous` is kept;
  - the affected modules run again.

---

## Appendix C: settings the UI may change

This is the console's `SETTINGS` allowlist (`bin/console-runner.py`), with the renames of §6.6. Each key is checked
against its pattern, and saving it runs the listed components again. A restart still waits for the maintenance window
unless "Apply Now" is chosen.

| Key | Components run again |
| --- | --- |
| `BACKUP_LOCAL_ENABLED`, `BACKUP_S3_ENABLED`, `BACKUP_ONCALENDAR`, `BACKUP_SERVER_DAYS`, `BACKUP_S3_DAYS`, `BACKUP_MIN_FREE_PERCENT`, `BACKUP_EXCLUDE`, `BACKUP_NOTIFY_SUCCESS` | backups, monitoring |
| `BACKUP_S3_ENDPOINT`, `BACKUP_S3_REGION`, `BACKUP_S3_BUCKET`, `BACKUP_S3_PREFIX`, `BACKUP_S3_ACCESS_KEY_ID`, `BACKUP_S3_SECRET_ACCESS_KEY` (secret) | backups, monitoring |
| `PUBLIC_HOST` | mysql, postgresql, redis |
| `MYSQL_TRUSTED_SOURCES`, `MYSQL_BUFFER_POOL_PERCENT`, `MYSQL_MAX_CONNECTIONS` | mysql |
| `POSTGRES_TRUSTED_SOURCES`, `POSTGRES_SHARED_BUFFERS_PERCENT`, `POSTGRES_MAX_CONNECTIONS`, `POSTGRES_ARCHIVE_TIMEOUT` | postgresql |
| `REDIS_MEMORY_MB` | none (it is the default for new Redis) |
| `ALERT_WEBHOOK_URL` (secret), `ALERT_TELEGRAM_CHAT_ID`, `WATCHDOG_MEMORY_PERCENT`, `WATCHDOG_DISK_PRUNE_PERCENT` | monitoring |

These are shown read-only:

- `MANAGED_MYSQL_ENABLED`, `MANAGED_POSTGRES_ENABLED`, `MYSQL_PUBLIC_PORT` and `POSTGRES_PUBLIC_PORT`;
- every other key, which is fixed after setup.

The console's `CONSOLE_ALLOWED_SOURCES` does not exist here (D11).

---

## Appendix D: changes in the revision of 2026-12-02

| Change | Why |
| --- | --- |
| The Zenyx Cloud 8 became the reference server, with exact sizing (§4) and `deploy/zenyx-cloud-8/` | The deployer was built for it; its numbers are now acceptance values and a test fixture. |
| No legacy (D11): no adoption, no deployer command names, no `.env.prod`, no `CONSOLE_*`, no compatibility window, no upgrade chain | The feature is new at 1.0.0. Adoption, the deployer's command names, and the M7 and test items that depended on them were removed. |
| Product names on the host, with a single name map (D8, §6.6) | Without adoption there is no reason for the old product's name in paths, units and images. The contract names stay. |
| `STRATO_S3_*` renamed `BACKUP_S3_*` | Provider-specific names; STRATO HiDrive stays the default. |
| Version 1.0.0 for everything; agent builds told apart by SHA-256 (D12, §6.1) | The version is kept. The earlier plan had a version bump in M8 and a protocol-compatibility window. |
| The UI section was rewritten on Apple's HIG (§8): thesis, signature element, design system, patterns, writing and glossary, accessibility floor, widths, review gates | Design basis requested. The earlier plan only scheduled a review. |
| The topology was stated (§2) | Where coolify-rs runs and how applications connect was implicit. Connection details now lead with the public endpoint. |
| Guards apply even with the flag off (D2) | Turning the flag off could otherwise allow a proxy on a database host. |
| Tasks are followed through one streaming connection (D7, §7.2) | coolify-remote has no connection reuse; polling the host every second would open one SSH connection a second. |
| Export downloads go through the `rpc` script and `export_read` (D7) | `Remote::open_read` takes a path; a path from a request must not reach it. |
| An error model, `check` endpoints, "Allow Servers", "Fill From S3 Storage", the CA download, audited secret views, pagination, export file-name rules | Gaps in the protocol, the UX and security. |
| Operational qualities (§11) | Speed, reliability, connections and observability were missing. |
| Coolify's server CA and the prune options (§10) | Two more interactions with Coolify on the host. |
| The Cloud 8 capacity rule, profile tests and a golden-matrix entry (§12) | The deployer's own acceptance rule was not carried over. |
| Docs: the release notes section, `deploy/`, `name-map.toml`, the moving guide (§13) | They follow from the changes above. |
