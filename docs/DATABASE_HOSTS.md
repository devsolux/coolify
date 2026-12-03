# Database hosts

A database host is a dedicated server that coolify-rs keeps for databases only. coolify-rs installs its agent,
`coolify-dbhost`, on the server and drives it from the web UI. The design is in
[ADR 0016](decisions/0016-database-hosts.md). Coolify has no database hosts: everything on this page is coolify-rs's own.

**Status: in development, off by default.** A server can be checked, set up and hardened as a database host, and
its settings and firewall changed from the web UI. The agent sets up the managed MySQL and its projects. It cannot set
up PostgreSQL, Redis, backups or health checks yet: their settings are kept, and the setup leaves them off.

## Switching it on

| Setting | Meaning |
|---|---|
| `COOLIFY_RS_DATABASE_HOSTS=on` | Turns the feature on. Any other value, or none, leaves it off. |
| `COOLIFY_RS_DBHOST_AGENTS` | The directory with the agent builds coolify-rs installs. Default: `/usr/share/coolify-rs/dbhost`. |

The agent directory holds `coolify-dbhost-x86_64`, `coolify-dbhost-aarch64` and a `SHA256SUMS` file that lists both
in `sha256sum` format. coolify-rs checks the hashes at startup. If the directory is missing or a hash does not match,
the feature still starts. Every task that needs the agent is refused, and the log says why.

With the feature on, coolify-rs creates the `coolify_rs_dbhosts` schema at startup, if it is missing. It skips this
when the database is read-only.

With the feature off:

- every `/ui/database-hosts` endpoint answers 404;
- the menus show no database host entries;
- no command goes to a server;
- the schema is not created.

If the schema exists, the guards below still apply. If database hosts exist, a warning is logged at startup.

## Which servers qualify

A server of the team can become a database host when all of these hold. Otherwise the UI lists every reason that
applies:

| Requirement | Message when it does not hold |
|---|---|
| Not a database host yet (a host whose setup failed may be set up again) | It is already a database host. |
| Not the server coolify-rs runs on | It runs coolify-rs. A database host needs a server of its own. |
| Not transferred to another team | It was transferred to another team. |
| SSH user `root` | Its SSH user is not root. A database host is managed as root. |
| Validated: reachable and usable | It is not reachable. Validate the server first. |
| A pinned host key, with host key checking on | Its SSH host key is not pinned. Validate the server, and keep host key checking on. |
| No applications, databases or services | It has resources. A database host needs a server without applications, databases or services. |
| Proxy type None | It has a Coolify proxy. Set the proxy to None first. |
| Not a build server | It is a build server. |
| Not in a Swarm | It is part of a Swarm. |

The server also needs Ubuntu 24.04 LTS on KVM, at least 4 GB of RAM, 2 vCPU and a 40 GB disk. The server check
tests these on the server. A Zenyx Cloud 8 (4 vCPU, 8 GB RAM, 150 GB disk) is the reference size.

## The server check

**Database Hosts → New Database Host** lets an owner or admin choose a qualifying server and press **Check Server**.
The check runs as a task:

1. **The agent.** coolify-rs reads the server's architecture and the SHA-256 of the agent it may already have.
   - If the installed agent is the build coolify-rs ships, nothing is uploaded.
   - Otherwise coolify-rs uploads the binary to `/usr/local/lib/coolify-dbhost/coolify-dbhost.new` and computes
     its SHA-256 on the server. Only a match is moved into place, atomically. A damaged upload replaces nothing.
   - coolify-rs then asks the agent for its version, protocol and hash, and stops if they differ from the build.
2. **The platform checks.** These are module 00 of database-deployer, with the deployer's thresholds and messages:
   - the operating system: Ubuntu 24.04, `x86_64` or `aarch64`, systemd as PID 1, KVM;
   - the resources: RAM, vCPU, the root disk and its free space;
   - the tools the agent needs.

   The checks read the server and change nothing. The configuration, port, DNS, clock and S3 checks come with the
   configuration.

The check is a task on the server, run by systemd, so it keeps running if the page is closed or coolify-rs restarts.
The server's menu has **Database Host → Activity**, where every task is listed with its log.

## Setting up a host

**New Database Host** has five steps, and nothing on the server changes before the last:

1. **Server**: a qualifying server of the team.
2. **Check**: the server check above.
3. **Configure**: the settings, grouped as Access, Engines, Backups, Alerts, Host and Advanced. The form comes from
   the server (`GET /ui/database-hosts/form`). A server that matches a profile in `deploy/` (the same vCPU count,
   RAM within 3% and disk within 5%) starts from that profile's recommended settings, without the components this
   agent cannot set up. As you type, coolify-rs checks the shape of the values and the agent checks the rest with the
   server's hardware and coolify-rs's address as the server sees it. Its messages show at the fields, and the
   capacity plan beside the form follows the settings.
4. **Review**: the components the setup runs, in order; a warning when backups are off or the plan is tight; the
   settings that differ from the defaults (secrets only say "Set"); and the user's password.
5. **Set Up**: one task, `enroll`. The agent writes `/etc/coolify-dbhost/host.env` (mode 0600), then runs the server
   check again with the settings and the server hardening. The host is Enrolling while it runs, then Ready, or Error
   when it fails. A host in Error can be set up again with the same or changed settings.

coolify-rs's own address is always kept in `SSH_ALLOWED_CIDRS` when the list is not empty, so the setup cannot shut
coolify-rs out.

## Server hardening

The hardening is database-deployer's module 01, in its order:

1. a check that coolify-rs's address keeps SSH access;
2. packages, the runtime directories, the clock (chrony and the time zone) and automatic security updates;
3. telemetry off, sysctl settings, swap;
4. ufw, then the port guard for Docker (below);
5. earlyoom, which stops a runaway helper before the kernel does and never chooses `mysqld`, `postgres`,
   `redis-server`, `valkey-server`, Docker, SSH or systemd; transparent huge pages off;
6. Docker Engine with coolify-dbhost's `daemon.json`, the registry login, and the images the host will use;
7. fail2ban, which never blocks coolify-rs's address, then sshd: keys only, and only when the server has an
   administrator key (otherwise the login methods stay as they are and the log says why);
8. journald's size limits.

The ufw and sshd changes are under the lockout guard.

## Managed MySQL

The MySQL component is database-deployer's module 02, in its order. It runs when `MANAGED_MYSQL_ENABLED` is on;
turned off, it stops the container and keeps the data in `/data/managed-mysql/data`.

1. The port guard's rules for `MYSQL_TRUSTED_SOURCES` are applied before the port is published. Without the guard
   (no server hardening yet), the component stops.
2. The Docker network `databases`, the directories under `/data/managed-mysql`, and the system accounts' passwords
   (generated once, root-only).
3. TLS: the host's CA in `/etc/coolify-dbhost/ca`, its certificate in `/data/client/ca.pem` for clients, and a
   server certificate for `managed-mysql` and `PUBLIC_HOST`.
4. `my.cnf` from the capacity plan, and the container `managed-mysql` (MySQL 8.4). A changed configuration restarts
   MySQL in the maintenance window, or at once with `--apply-now`. A changed certificate is reloaded without a
   restart.
5. The system accounts and the account procedures of the `managed` schema, then every project in the registry.
   Each project's account is then tested (below).
6. The exposure check: MySQL listens on the public port only when other servers may connect, and on nothing else.

The `/data/managed-mysql` layout, the container, the network, the `managed` schema and the internal `deployer_*`
accounts keep database-deployer's names, so a host's data and its clients look the same.

## Projects

A project is an application's share of the host: on each engine it gets a database and an account of its own, named
after the project (dashes become underscores). The registry is on the host, in
`/data/managed-mysql/projects/<name>/`: `project.conf`, the password (root-only) and `connection.env`.

- **Names** have 2 to 24 lower-case letters, digits and dashes, start with a letter, and are not reserved.
- **Tenant prefix** (MySQL, optional): the project may also create databases whose names start with the prefix,
  for example `shop_t_acme`, one per tenant. A prefix may not cover another project's database or an existing one.
- **Accounts** connect over TLS only, have the privileges of database-deployer's projects on their own databases,
  and nothing on the others or on the server.
- **Self-test**: after a project is created and on **Test**, the agent connects as the project's account from a
  container on the `databases` network, as an application does. The account must reach its own database and must be
  refused everything else: other projects' databases, the system schemas, account management, and connections
  without TLS. Every refusal must be a privilege or transport error; any other answer fails the test.
- **New Password** gives the account a new password at once. The project's name must be typed to confirm it, in the
  web UI and again on the host. Applications that use the old password cannot connect until they get the new one.

## Connecting applications

**Connection** shows a project's details: the public host and port when other servers may connect (only from the
trusted addresses in Settings), the values for containers on the host itself (attached to the `databases` network),
the CA certificate to verify the server with, and the whole `connection.env`. The password is masked until you show
it. coolify-rs reads the details from the host each time, never stores them, answers with `Cache-Control: no-store`,
and records in the audit log who viewed them.

## The lockout guard

Before the hardening changes ufw or sshd, the agent saves their files and starts a systemd timer that puts them back
after 120 seconds. After the change the task waits for coolify-rs to open a new connection: every `rpc` confirms
the change. While an `enroll`, `module` or `settings_set` task runs, coolify-rs calls the agent every 20 seconds for
that reason. Without a confirmation the task puts the files back itself and fails, and if the task dies, the timer
does it. The Overview then says which change was undone, until the next hardening succeeds.

## The host's pages

The server menu's **Database Host** has, for a host:

- **Databases**: one row per project and engine, with the state of its container, its size and who may reach it.
  **Show All Databases** lists every database on the host and the project it belongs to (a project's own, a tenant,
  or none). Owners and admins create projects (**New Project**, checked as you type), open **Connection**, run
  **Test**, and give a project a **New Password**.
- **Overview**: what needs attention first (a change the lockout guard undid, a restart the updates need, backups
  off, figures that are not live), then memory, disk, load and uptime, the capacity plan, and the port guard.
- **Settings**: the form of step 3. The keys that cannot change after setup are read-only. A secret is never shown:
  it says it is set, and can be replaced or removed. As you type, the agent says which components a save runs again.
  **Save** runs them as one task (`settings_set`). **Run Again** runs one component with the saved settings.
- **Firewall**: the port guard for IPv4 and IPv6, who may reach each engine (changed in Settings), the rules added
  here, and every port a container publishes with who can reach it. **Add Rule** opens a published port to a list of
  addresses or networks; **Close Port** removes its rules. Both are tasks.
- **Activity**: every task with its log.

Members see these pages; owners and admins change them. coolify-rs stores every reading. When the server cannot be
reached, the pages show the last reading and its age, and nothing can be changed.

## The port guard

Docker publishes container ports in its own iptables chains, past ufw. The guard (`coolify-dbhost-firewall.service`)
adds a chain to `DOCKER-USER`, for IPv4 and IPv6, that drops new connections to published ports from outside, except
through the trusted interfaces (`FIREWALL_TRUSTED_INTERFACES`), from the engines' allowed addresses, and from the
rules added on the Firewall page (`/etc/coolify-dbhost/firewall.rules`). Docker does not start without the guard,
and every Docker start applies it again.

## The agent on the server

An operator with SSH access can use the agent directly, as root:

| Command | What it does |
|---|---|
| `coolify-dbhost version` | The version and protocol. |
| `coolify-dbhost preflight` | The server check with the current settings; changes nothing. |
| `coolify-dbhost deploy <component> [--apply-now]` | Runs a component again (`preflight`, `harden`, `mysql`). With `--apply-now`, a changed MySQL configuration restarts MySQL at once. |
| `coolify-dbhost project list` | The projects and their databases. |
| `coolify-dbhost project create NAME [ENGINE...] [--prefix PREFIX]` | Creates a project (MySQL when no engine is given), then tests its account. |
| `coolify-dbhost project show NAME [ENGINE]` | Prints the project's `connection.env`, password included. |
| `coolify-dbhost project test NAME [ENGINE]`, `rotate NAME [ENGINE]` | The self-test, or a new password. |
| `coolify-dbhost capacity [--json]` | The memory and disk plan. |
| `coolify-dbhost firewall list` | Published ports and who can reach them. |
| `coolify-dbhost firewall allow PORT[/udp] SOURCE...`, `deny PORT[/udp]` | Opens or closes a published port. |
| `coolify-dbhost firewall apply`, `status`, `remove` | The port guard. |
| `coolify-dbhost job list`, `job status <id>` | The tasks and their logs. |
| `coolify-dbhost lockout rollback` | Puts back SSH and firewall settings nobody confirmed (the timer runs it). |

## Generated configuration

The agent writes `my.cnf`, `postgresql.conf` and the capacity plan exactly as database-deployer's generators do.
`crates/coolify-dbhost/tests/golden.rs` compares them byte for byte with the files in `compat/dbhost/golden/`.
`compat/dbhost/regen-golden.sh <database-deployer checkout>` writes those files again with the deployer's own
generators. It runs them in an Ubuntu 24.04 container without network, from a copy of the checkout's `lib/` and
`scripts/` only, never its `.env`.

## Tasks

- Each task has the same id on the server and in coolify-rs. Its states are Queued, Waiting (for a lock another task
  holds), Running, Succeeded and Failed.
- coolify-rs copies the server's log as the task runs. After a dropped connection or a restart, the copy resumes
  where it stopped, so no line is lost or repeated.
- After a restart, coolify-rs follows every task it had not seen end. A task the server never received ends as Failed:
  "The task stopped without finishing."
- If a server stays unreachable, coolify-rs stops following after 12 tries in a row. Opening the server's Activity
  starts it again.
- A server has at most 10 tasks that have not ended. Tasks and their logs are kept for 14 days, on the server and in
  coolify-rs.

## Guards

Once the schema exists, a server that is a database host refuses the following. This holds whether the feature is on
or off:

| Action | Answer |
|---|---|
| Creating a resource on it (API and UI) | 403: "This server is a database host. Choose another server for this resource." |
| Starting or restarting Coolify's proxy | "This server is a database host, so coolify-rs does not start a proxy on it." |
| Deleting the server (API and UI) | 422: "This server is a database host. Remove the database host before you delete the server." |
| Transferring the server | 422: "This server is a database host. Remove the database host before you transfer the server." |
| Installing Docker while validating the server | The validation stops with: "This server is a database host, so coolify-rs does not install or configure Docker on it. Its agent manages Docker." |
| Pruning Docker volumes and networks in the cleanup | Skipped, with a log entry: "Skipped: volumes and networks are not pruned on a database host." |
| Removing images in the cleanup | Only dangling images are pruned (`docker image prune -f`). The images the agent pulled carry no Coolify label, so Coolify's image cleanup would remove those not in use. |

A server whose proxy type is None never starts a proxy anyway, so the proxy guard changes nothing on Coolify's own
path. The Docker install would merge Coolify's `daemon.json` and restart Docker under the databases, a volume prune
would delete a stopped database's data, and the image cleanup would delete the images a restore or an upgrade is
about to use, so none of them runs on a database host. The rest of the cleanup (Coolify's stopped containers, the
build cache, old helper images) still runs.

## Endpoints

All of these are under the web UI's session guard: a session cookie, CSRF on writes, and the team's two-factor and
forced-reset rules. `{server}` is the server's uuid, and another team's server is not found.

| Endpoint | Who | Answer |
|---|---|---|
| `GET /ui/database-hosts/nav` | members | `{enabled, admin, servers}`: `servers` are the uuids of the team's hosts |
| `GET /ui/database-hosts` | members | `{hosts: [...], admin}` |
| `GET /ui/database-hosts/eligible-servers` | owners and admins | `{servers: [{uuid, name, ip, eligible, reasons}]}` |
| `POST /ui/database-hosts/preflight` `{server}` | owners and admins | 202 `{job}`. 422 with `reasons` if the server does not qualify, 409 at 10 unfinished tasks, 503 without agent builds |
| `GET /ui/database-hosts/{server}/status` | members | `{host, eligible, reasons, admin}` |
| `GET /ui/database-hosts/{server}/jobs?page=` | members | `{jobs, total, page, per_page}` (20 per page, newest first) |
| `GET /ui/database-hosts/{server}/jobs/{id}?after=` | members | `{job, lines, next}`: up to 500 log lines after line `after` |
| `GET /ui/database-hosts/form` | members | `{groups, fields}`: the settings form |
| `GET /ui/database-hosts/setup?server=` | owners and admins | `{facts, available, client, profile, values}`: the starting values of step 3 |
| `POST /ui/database-hosts/check` `{server, values, secrets}` | owners and admins | `{ok, changed, modules, resolved, capacity}`, or 422 with `errors` by key |
| `POST /ui/database-hosts` `{server, values, secrets, password}` | owners and admins | 202 `{job}`. 422 for a wrong password or invalid settings, 409 when the server is a host already |
| `GET /ui/database-hosts/{server}/overview`, `/capacity`, `/settings`, `/firewall` | members | `{data, observed_at, live, error, host, admin}`. 404 for a server that is not a host, 502 when the server cannot be reached and nothing was read before |
| `POST /ui/database-hosts/{server}/settings/check` `{values, remove, secrets}` | owners and admins | As `check`, for a change of a host |
| `PATCH /ui/database-hosts/{server}/settings` `{values, remove, secrets}` | owners and admins | 202 `{job}` |
| `POST /ui/database-hosts/{server}/modules/{module}` | owners and admins | 202 `{job}` |
| `GET /ui/database-hosts/{server}/firewall/servers` | owners and admins | `{servers}`: the team's other servers, for "Allow Servers" |
| `POST`, `DELETE /ui/database-hosts/{server}/firewall/rules` `{port, sources}` | owners and admins | 202 `{job}` |
| `GET /ui/database-hosts/{server}/databases?all=` | members | `{data: {rows, engines, available, all?}, observed_at, live, error, host, admin}`; `all=1` adds every database |
| `GET /ui/database-hosts/{server}/databases/{project}/{engine}` | owners and admins | The connection details, with `Cache-Control: no-store`. Audited as `database_show`. 404 for a project without a database on that engine |
| `POST /ui/database-hosts/{server}/projects/check` `{name, engines, prefix}` | owners and admins | The names a new project would get, or 422 with `errors` by field |
| `POST /ui/database-hosts/{server}/projects` `{name, engines, prefix}` | owners and admins | 202 `{job}` (`database_create`) |
| `POST /ui/database-hosts/{server}/databases/{project}/{engine}/test` | owners and admins | 202 `{job}` (`database_test`) |
| `POST /ui/database-hosts/{server}/databases/{project}/{engine}/password` `{confirm}` | owners and admins | 202 `{job}` (`database_rotate`). 422 unless `confirm` is the project's name |

A write to a host that is not Ready or Degraded answers 409. A write while the installed agent is not the build
coolify-rs ships fails and asks to run the server check, which updates it. Secrets go to the agent apart from the
other settings and are never stored or logged by coolify-rs.

## What coolify-rs stores

The `coolify_rs_dbhosts` schema has five tables:

- `hosts`: the enrollment;
- `observations`: what coolify-rs last read from a host, without secrets (the connection details are never kept);
- `jobs`: the task records, with the byte offset in the server's log that has been copied;
- `job_lines`: the copied log lines;
- `audit`: who started what, from which address.

The schema has no foreign key into Coolify's tables and changes none of them. Dropping it leaves Coolify's data as it
was. Database passwords, the backup key, the S3 secret and the webhook URL stay on the host. coolify-rs never stores
them.

## Building the agent

The agent is `apps/coolify-dbhost`, a static Linux binary for `x86_64-unknown-linux-musl` and
`aarch64-unknown-linux-musl`. Its protocol is `coolify-dbhost@1.0.0`, and builds are told apart by their SHA-256.

`make dbhost-agent` (or `scripts/dbhost-agent.sh <dir>`) builds both with the `dbhost-agent` profile and writes them,
with their `SHA256SUMS`, to `target/dbhost-agent`. The pinned toolchain has both targets, and they link with
`rust-lld` (`.cargo/config.toml`), so the build needs no C cross-compiler. The release image builds them the same
way and puts them in `/usr/share/coolify-rs/dbhost`, the default of `COOLIFY_RS_DBHOST_AGENTS`.
