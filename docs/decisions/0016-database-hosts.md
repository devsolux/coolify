# ADR 0016: Database hosts

Status: accepted (2026-12-02)

## Context

database-deployer turns one dedicated Ubuntu 24.04 server into a managed database host for many projects:

- a shared MySQL 8.4 and a shared PostgreSQL 16 to 18 (with pgvector and pgBackRest), and one Redis per project;
- TLS from a CA that lives on the server;
- a port guard in `DOCKER-USER` that lets only allowed addresses reach the database ports;
- encrypted backups with restic and pgBackRest, point-in-time recovery, and guided restores;
- health checks with webhook alerts, and a weekly maintenance window.

It is about 11,100 lines of Bash and Python. Operators drive it over SSH, or through a small web console whose
actions run through a root runner that accepts a closed set of requests.

coolify-rs takes this over as **database hosts**: the deployer's logic, ported unchanged, and operated from
coolify-rs's web UI instead of the command line and the console. The port follows database-deployer at `a917bde`.
Later deployer changes are tracked in `compat/dbhost/mapping.toml`.

Coolify has no such feature, so none of this is a port of upstream. It must not change anything upstream does.

## Decision

### 1. A core feature, not a plugin

Plugins cannot run commands on servers, have no timers, and reach only public HTTPS hosts (ADR 0010 §3,
ADR 0011 §6). A database host needs root on its server by nature. ADR 0011 §6 allows server commands only "as a
closed, declarative set of operations, each reviewed like an API endpoint, not as a shell". The deployer's console
runner is already that, and this ADR keeps that shape (section 5).

### 2. Off by default; the guards outlive the switch

- `COOLIFY_RS_DATABASE_HOSTS=on` turns the feature on. It is an environment variable, like `COOLIFY_RS_PLUGINS`.
- While it is off, every `/ui/database-hosts` route answers 404, no menu entry appears, no command is sent, and the
  schema is not created on a database that never had it.
- **The guards outlive the switch.** Once the schema exists, an enrolled server refuses resource placement, a
  proxy start, deletion and transfer, whether the feature is on or off. Turning the feature off must not make it
  possible to put a Coolify proxy on a database host.
- With the feature on, Coolify's pages, API and the commands sent to every other server stay the same.

### 3. Dedicated servers

A database host is an existing Coolify server that:

- is validated, with a pinned host key;
- connects as root;
- runs Ubuntu 24.04 on KVM;
- has no Coolify resources and no Coolify proxy (proxy type none);
- is not the server coolify-rs runs on.

The port guard drops every published port it does not know, the deployer sizes memory for the whole machine, and the
maintenance window restarts containers. A Coolify resource on the same server would break, or break the host.

### 4. An agent on the host

coolify-rs installs one static binary, `coolify-dbhost` (`apps/coolify-dbhost`), at
`/usr/local/lib/coolify-dbhost/coolify-dbhost`. It holds the deployer's logic, written in Rust: the setup modules,
the commands, the timers' work, and the closed request set of `console-runner.py`.

The logic runs on the host because:

- backups, the WAL archive, health checks, alerts and maintenance must keep running while coolify-rs is down;
- the port guard must be in place at boot, before Docker publishes a port;
- a restore can run for hours, and coolify-rs's own jobs are tokio tasks that a restart drops.

The agent calls the tools the deployer calls (`docker`, `openssl`, `iptables`, `systemctl`, `systemd-run`, `ufw`,
`curl`, `ss`, `journalctl`) with the same arguments, through an argument array and never through a shell.

Rejected:

- **Agentless scripts over SSH.** No guard at boot, no backups or alerts without coolify-rs, and a restart kills a
  running restore.
- **Installing the deployer's scripts.** The logic would not live in this repository, and reviews would need two
  languages.
- **A plugin.** See section 1.

### 5. Transport: one fixed command

coolify-rs reaches the agent only through coolify-remote (ADR 0009), with the pinned host key. Every call sends the
same script; only the request inside changes:

```sh
exec /usr/local/lib/coolify-dbhost/coolify-dbhost rpc <<'COOLIFY_DBHOST_EOF'
<the JSON request in base64, 76 columns per line>
COOLIFY_DBHOST_EOF
```

- Base64 has no character a quoted heredoc interprets, and it cannot contain the delimiter, so no byte of a request
  becomes shell syntax. A unit test proves it.
- Secrets travel inside the request, never in argv.
- The request names an action from a closed set. The agent checks every field again; coolify-rs's checks are not the
  only line of defence.
- The SSH user must be root: coolify-remote rewrites a non-root user's script line by line for sudo, which a heredoc
  body cannot go through unchanged.
- Reads answer at once; coolify-rs waits 60 s for one. Writes become jobs on the host (section 7) and answer with
  the job; coolify-rs waits 120 s for that answer.
- Following a running job uses one streaming connection per job, resumed by byte offset, not a connection per poll.
  The agent writes a heartbeat on every change of state and at least every 15 s, so 45 s without an event means the
  connection is gone. coolify-rs then reconnects after 1 s, doubling up to 30 s. After 12 failures in a row it stops
  until someone opens the server's Activity, which starts following again.
- Every 60 s coolify-rs reads the `overview` of each Ready or Degraded host (a read: the figures, the engines with
  their versions and connections, the timers and the containers) and stores it. A host it cannot reach becomes
  Degraded; one that answers again becomes Ready. The hosts list and the Overview show this reading.
- The `ca` read answers the host's CA certificate, which is public material, so every member may download it.

The request and answer:

```json
{"protocol": "coolify-dbhost@1.0.0", "id": "<uuid>", "action": "agent_info", "args": {}, "confirm": null, "secrets": {}}
{"ok": true, "data": {}}
{"ok": true, "job": {"id": "<uuid>", "state": "queued"}}
{"ok": false, "error": {"code": "invalid", "field": "name", "message": "..."}}
```

Error codes: `invalid`, `conflict`, `not_found`, `refused`, `busy`, `agent_mismatch`, `failed`.

### 6. Identity of the agent: version 1.0.0 and a hash

- The agent and the protocol carry coolify-rs's release, 1.0.0 (`coolify-dbhost@1.0.0`).
- Builds are told apart by the binary's SHA-256, not by a version. coolify-rs uploads the binary it ships, checks the
  hash after the upload, and compares it on every connection through `agent_info`.
- Any difference is the "agent mismatch" state: only `agent_info` and the job reads work until an admin presses
  "Update Agent". Updates never happen on their own.
- There is no compatibility window between builds: coolify-rs talks only to the build it ships.
- The server check of a server that is not a database host yet installs the agent, or replaces another build,
  because an admin started that check. The binary goes to `coolify-dbhost.new` beside the agent. Its SHA-256 is
  computed on the server and compared in coolify-rs, and only a match is moved into place (`mv -f`, atomic). A damaged
  upload replaces nothing. On an enrolled host, only "Update Agent" replaces the agent.
- coolify-rs reads the builds it ships from `COOLIFY_RS_DBHOST_AGENTS` (default `/usr/share/coolify-rs/dbhost`):
  `coolify-dbhost-x86_64`, `coolify-dbhost-aarch64`, and a `SHA256SUMS` that lists both. It checks them at startup.
  Without a valid set, every task that needs the agent is refused with the reason, and the rest of the feature works.

### 7. Jobs run under systemd on the host

A write is checked, stored as `/var/lib/coolify-dbhost/jobs/<id>/request.json` (mode 0600), and started with
`systemd-run --unit=coolify-dbhost-job-<id> --collect`. It survives coolify-rs restarts and dropped connections.

- The job id is the request id, so a retried request finds the job it already started instead of starting another.
- The log is JSON lines (`ts`, `level`, `component`, `msg`, optional `progress`), with secrets redacted before
  anything is written. The job deletes `request.json` as soon as it has read it.
- States: `queued`, `waiting` (for one of the deployer's locks), `running`, `succeeded`, `failed`.
- Jobs are kept 14 days on the host and in coolify-rs.
- coolify-rs keeps a record of each job (`jobs`) and a copy of its log (`job_lines`, numbered from 1), with the byte
  offset in the host's log it has copied up to. Following resumes from that offset, so a reconnect or a restart
  neither loses nor repeats a line.
- After a restart, coolify-rs follows every job it had not seen end. A job the host does not know (coolify-rs stopped
  before the host got it) ends as failed: "The task stopped without finishing."
- One process follows a job at a time. The Activity page asks for following on every read, so following starts again
  by itself once a host is reachable.
- A server has at most 10 jobs that have not ended; an eleventh is refused.

### 8. The host is the source of truth

The configuration (`/etc/coolify-dbhost/host.env`, mode 0600), the project registries under `/data`, and every
secret live on the host. coolify-rs keeps the enrollment, a cache of what it last read without secrets, job records
and its own audit rows. It never stores database passwords, the backup key, the S3 secret or the webhook URL.

### 9. coolify-rs's data: the `coolify_rs_dbhosts` schema

Created at startup while the feature is on, like `coolify_rs_plugins`: tables `hosts`, `observations`, `jobs`,
`job_lines` and `audit`. It has no foreign key into Coolify's tables and never changes them, so Coolify can take the database back. It
is defined once with `CREATE … IF NOT EXISTS`, with no upgrade chain.

### 10. Names: contract unchanged, product names new

Everything clients and data depend on keeps the deployer's name: the `/data` layout, container names, the `databases`
network, the `DB-GUARD` chain, the `managed` schema and its procedures, the internal accounts, the keys of
`connection.env`, manifest format 3, the restic tags and the pgBackRest stanza. Paths, units, images, labels and
commands that carried the deployer's own name now carry `coolify-dbhost`, and the provider-specific `STRATO_S3_*` keys
become `BACKUP_S3_*`. `compat/dbhost/name-map.toml` lists every rename.

### 11. No legacy

There is nothing older to stay compatible with:

- servers set up by database-deployer are not adopted; their data moves with per-project export and import;
- no deployer command names, no `.env.prod` fallback, no console keys;
- no compatibility window between agent builds, and no upgrade chain for the schema;
- restore reads manifest format 3 only.

### 12. The UI: coolify-rs's own pages, designed with Apple's HIG

The pages have no upstream counterpart, so ADR 0008 does not fix their design. They follow Apple's Human Interface
Guidelines through the `apple-design` skill, inside coolify-rs's chrome:

- the app's own tokens, components and generated icons; no new visual language;
- the recovery timeline is the one defining element;
- sheets for short tasks, full pages for multi-step flows, destructive actions that are never the default;
- WCAG 2.2 AA as the floor;
- each page passes an `apple-design` review with no Critical or High finding open, and the `ui-finish-gate-reviewer`.

The UI renders what the API returns. Validation, sizing and every rule live in Rust.

### 13. Access

The endpoints live under `/ui/database-hosts`, behind `ui_guard` (session, CSRF, team scope). They are not in
`ROUTES`, which lists upstream's routes only. A server is named by its Coolify uuid, and another team's server is not
found. `docs/DATABASE_HOSTS.md` lists the endpoints. Members read; team owners and admins write; destructive actions also
need the password; connection secrets need `read:sensitive`, are sent with `Cache-Control: no-store`, and every view
is audited.

## Consequences

- An enrolled server gets an extra binary, systemd units and timers, and cannot hold Coolify resources or a proxy.
  `docs/KNOWN_LIMITATIONS.md` lists this.
- Root SSH is required for database hosts.
- coolify-rs ships the agent for `x86_64` and `aarch64` Linux (musl) beside its own binary.
- `docs/SECURITY_MODEL.md` gains the agent's trust boundary: the agent is root on the host, the host trusts
  coolify-rs's key, and coolify-rs treats every answer from the host as untrusted input.
- The deployer's test suites become the reference: golden files from its generators, its validation rules as tables,
  and its integration scenarios in a lab.
