# Database hosts

A database host is a server where coolify-rs runs and looks after databases. It is either a dedicated server that
coolify-rs keeps for databases only, or the server coolify-rs itself runs on, shared with coolify-rs, its proxy and its
applications. coolify-rs installs its agent, `coolify-dbhost`, on the server and drives it from the web UI. The design
is in [ADR 0016](decisions/0016-database-hosts.md), and the shared host in
[ADR 0021](decisions/0021-database-host-on-the-coolify-server.md). Coolify has no database hosts: everything on this
page is coolify-rs's own.

**Status: complete, off by default** until the checklist on a real server
([Zenyx Cloud 8](../deploy/zenyx-cloud-8/README.md)) has been run. A server can be checked, set up and hardened as a database host,
and its settings and firewall changed from the web UI. The agent sets up the managed MySQL, the managed PostgreSQL, and
a Redis per project, with the projects' databases and accounts, and backs them up to the server and to S3, with a
nightly backup and a weekly check. It restores any part of a backup, or a database to a point in time, in place or
beside the original, and exports and imports single databases. It checks the host's health every five minutes, alerts a
webhook about problems and their recovery, and runs a weekly maintenance window. A lost host is recovered onto a new
server from its backups, the agent is updated from the host's Overview, and a host can be removed while its databases
keep running.

## Switching it on

| Setting | Meaning |
|---|---|
| `COOLIFY_RS_DATABASE_HOSTS=on` | Turns the feature on. Any other value, or none, leaves it off. |
| `COOLIFY_RS_DBHOST_AGENTS` | The directory with the agent builds coolify-rs installs. Default: `/usr/share/coolify-rs/dbhost`. |

On a server installed with `install.sh`, add `COOLIFY_RS_DATABASE_HOSTS=on` to `/data/coolify/source/.env` and
recreate the `coolify` container, as described in [Change a setting](INSTALL.md#change-a-setting). The image already
holds the agent directory.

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
applies. The server coolify-rs runs on becomes a [shared host](#a-database-host-on-the-coolify-rs-server), which keeps
its resources and its proxy, so the two rows marked "dedicated" do not apply to it:

| Requirement | Message when it does not hold |
|---|---|
| Not a database host yet (a host whose setup failed may be set up again) | It is already a database host. |
| Not transferred to another team | It was transferred to another team. |
| SSH user `root` | Its SSH user is not root. A database host is managed as root. |
| Validated: reachable and usable | It is not reachable. Validate the server first. |
| A pinned host key, with host key checking on | Its SSH host key is not pinned. Validate the server, and keep host key checking on. |
| No applications, databases or services (dedicated) | It has resources. A database host needs a server without applications, databases or services. |
| Proxy type None (dedicated) | It has a Coolify proxy. Set the proxy to None first. |
| Not a build server | It is a build server. |
| Not in a Swarm | It is part of a Swarm. |

The server also needs Ubuntu 24.04 LTS on KVM, at least 4 GB of RAM, 2 vCPU and a 40 GB disk. The server check
tests these on the server. A Zenyx Cloud 8 (4 vCPU, 8 GB RAM, 150 GB disk) is the reference size.

## A database host on the coolify-rs server

An installation with a single server can make that server a database host too. Its placement is **shared**, and every
other server's is **dedicated**. The server decides it: the server coolify-rs runs on (Coolify's `localhost`,
`host.docker.internal`) can only be shared, and every other server only dedicated. coolify-rs does not store it; the
agent keeps it in `host.env` as `HOST_PLACEMENT`, which coolify-rs sets at setup and at recovery, and nobody changes
afterwards. The agent refuses a shared setup where no `coolify` container runs, and a dedicated one where it does.

On a shared host, everything the agent does is limited to what is its own:

- **Hardening** creates the agent's directories, reserves its local ports, installs only the tools it lacks without
  upgrading anything, checks Docker (27 or later, with Compose), installs the port guard and signs in to Docker Hub
  when a user is set. It leaves `daemon.json`, Docker's packages, ufw, sshd, fail2ban, kernel parameters, earlyoom,
  swap, huge pages, the time zone, journald, apt's settings and the mode of `/data` as they are.
- **Settings** that only configure those are not offered, and a value away from the default is refused:
  `SERVER_TIMEZONE`, `APT_UPGRADE`, `SWAP_SIZE_MB`, `DOCKER_LIVE_RESTORE`, `SSH_ALLOWED_CIDRS`, `SSH_HARDENING`,
  `FAIL2BAN_IGNORE_IPS`, `DOCKER_ADDRESS_POOL_BASE` and `DOCKER_ADDRESS_POOL_SIZE`.
- **Memory**: the capacity plan sizes MySQL, PostgreSQL and Redis for `SHARED_MEMORY_PERCENT` of the memory
  (**Memory for Databases (%)** under Engines, 50 by default, 10 to 80), with no system reserve and no swap of its
  own. The rest is coolify-rs's, its database's, the proxy's and the applications'. It can be changed after setup and
  applies to MySQL and PostgreSQL.
- **The port guard** guards only the engines' public ports and the ports of the Firewall page's rules; everything else
  returns to Docker's own chains, so the proxy and the applications stay reachable. See [The port guard](#the-port-guard).
- **Cleanup, health checks and the published-port list** look only at the agent's own containers (the label
  `coolify-dbhost.managed=true`, or `managed-mysql` and `managed-postgresql`). The build cache, the journal and the
  logs in `/var/log` are left to Coolify and the server's owner, and the health checks do not ask for ufw.
- **Removal** looks only at the agent's own published ports, so a shared host can always be removed with its agent.
- **Recovery** onto the coolify-rs server makes a shared host from a dedicated host's backup: the settings a shared
  host does not use are dropped, each with a note in the log. It restores neither `/root/.docker/config.json` nor the
  mode of `/data`, and a shared host's backups do not carry that file.

coolify-rs keeps placing resources on a shared host, under the rule for the server it runs on (only an owner or an
admin places them there), and keeps its proxy there. Applications on that server reach the databases on the
`databases` network. Coolify's image cleanup keeps running there, without the agent's images.

A shared host fails with the server: Coolify, its applications and the databases go down together, and a restore
starts with reinstalling Coolify. The applications and the databases also compete for the server's memory, CPU and
disk. The setup, and a recovery onto that server, say so before they start. The capacity plan shows the databases'
share next to the server's whole memory (`share` in `coolify-dbhost capacity --json`), and its disk plan counts the
data together with Coolify and its applications.

## The server check

**Database Hosts → New Database Host** lets an owner or admin choose a qualifying server and press **Check Server**.
The check runs as a task:

1. **The agent.** coolify-rs reads the server's architecture and the SHA-256 of the agent it may already have.
   - If the installed agent is the build coolify-rs ships, nothing is uploaded.
   - Otherwise coolify-rs uploads the binary to `/usr/local/lib/coolify-dbhost/coolify-dbhost.new` and computes
     its SHA-256 on the server. Only a match is moved into place, atomically. A damaged upload replaces nothing.
   - coolify-rs then asks the agent for its version, protocol and hash, and stops if they differ from the build.
2. **The platform checks.**
   - the operating system: Ubuntu 24.04, `x86_64` or `aarch64`, systemd as PID 1, KVM;
   - the resources: RAM, vCPU, the root disk and its free space;
   - the tools the agent needs.

   The checks read the server and change nothing. The configuration, port, DNS, clock and S3 checks come with the
   configuration.

The check is a task on the server, run by systemd, so it keeps running if the page is closed or coolify-rs restarts.
The server's menu has **Database Host → Activity**, where every task is listed with its log.

## Setting up a host

**New Database Host** has five steps, and nothing on the server changes before the fifth:

1. **Server**: a qualifying server of the team.
2. **Check**: the server check above.
3. **Configure**: the settings, grouped as Access, Engines, Backups, Alerts, Host and Advanced. The form comes from
   the server (`GET /ui/database-hosts/form`). A server that matches a profile in `deploy/` (the same vCPU count,
   RAM within 3%, and disk within 5% of the profile's size in GiB or of the same size sold in decimal GB) starts from
   that profile's recommended settings, without the components this agent cannot set up. As you type, coolify-rs
   checks the shape of the values and the agent checks the rest with the server's hardware and coolify-rs's address
   as the server sees it. Its messages show at the fields, and the capacity plan beside the form follows the settings.
4. **Review**: the components the setup runs, in order; a warning when backups are off or the plan is tight; the
   settings that differ from the defaults (secrets only say "Set"); and the user's password.
5. **Set Up**: one task, `enroll`. The agent writes `/etc/coolify-dbhost/host.env` (mode 0600), then runs the server
   check again with the settings and the server hardening. The host is Enrolling while it runs, then Ready, or Error
   when it fails. A host in Error can be set up again with the same or changed settings.

Setup and recovery need a fresh server: both refuse one that has `/data/managed-mysql`, `/data/managed-postgresql`
or `/data/redis` already. The agent marks a setup it starts (`/var/lib/coolify-dbhost/enroll-in-progress`) and a
recovery it starts, so an interrupted one can run again on the same server, and neither can start while the other is
unfinished.

With backups on, one more page follows the setup, **Backup Key**: how to copy the backup key off the server, and
**I Have Saved It** (see [Backups](#backups)). **Later** leaves it for the Backups page; the Overview reminds you until
then.

coolify-rs's own address is always kept in `SSH_ALLOWED_CIDRS` when the list is not empty, so the setup cannot shut
coolify-rs out.

## Server hardening

The hardening runs in this order:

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

The ufw and sshd changes are under the lockout guard. A shared host's hardening is shorter: see
[A database host on the coolify-rs server](#a-database-host-on-the-coolify-rs-server).

## Managed MySQL

The MySQL component runs when `MANAGED_MYSQL_ENABLED` is on, in this order; turned off, it stops the container and
keeps the data in `/data/managed-mysql/data`.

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

The `/data/managed-mysql` layout, the container, the network, the `managed` schema and the internal `dbhost_*`
accounts are part of the host's contract (ADR 0016, section 10): they keep their names from build to build, so a
host's data and its clients stay valid.

## Managed PostgreSQL

The PostgreSQL component runs when `MANAGED_POSTGRES_ENABLED` is on, in this order; turned off, it stops the
container and keeps the data in `/data/managed-postgresql/data`.

1. The port guard's rules for `POSTGRES_TRUSTED_SOURCES`, before the port is published, as for MySQL.
2. The directories under `/data/managed-postgresql`, the superuser's password (generated once, root-only), and TLS
   with the host's CA and a server certificate for `managed-postgresql` and `PUBLIC_HOST`.
3. The image `coolify-dbhost/postgresql:<version>`: the official PostgreSQL image with pgBackRest and pgvector,
   built on the host and rebuilt only when its Dockerfile or the base image changes.
4. `postgresql.conf` from the capacity plan, checked by `postgres` itself before it is written, and `pg_hba.conf`:
   only TLS with a password from outside the container, and the superuser only inside it. A setting that needs a
   restart waits for the maintenance window, or is applied at once with `--apply-now`.
5. The server-wide rights: no role connects to a database it was not given. Then every project in the registry.
6. The exposure check, as for MySQL.

`POSTGRES_VERSION` (16, 17 or 18) is fixed once the server holds data: a different version never initialises an empty
server beside the existing one, because a major upgrade is a migration (a dump and a restore). Without a backup target,
`archive_command` is `/bin/true` and the WAL is not kept, so there is no point-in-time recovery. With one, pgBackRest
archives every WAL segment to it (see [Backups](#backups)).

## Redis

Redis has no server of its own: each project that asks for one
gets its own container, `redis-<project>`, from `REDIS_IMAGE`, on the `databases` network. The component applies the
port guard, makes sure of the network and the CA, pulls the image, then sets up every Redis in the registry
(`/data/redis/<project>/`) and tests it.

- **Accounts**: the application signs in as `default` with a plain `AUTH password`; it may use every key and command
  except the administrative ones (`CONFIG SET`, `SHUTDOWN`, `ACL`, ...). A second account, `dbhost`, is for the
  agent. Passwords reach Redis through standard input and clients through env files, never through a process's
  arguments.
- **TLS**: port 6380 takes TLS with the host's certificate; port 6379 takes plain connections, and only containers
  on the `databases` network reach it.
- **Memory**: each Redis has a limit (`REDIS_MEMORY_MB`, or the project's own), as `maxmemory` and as the container's
  memory limit without swap. A durable Redis keeps an append-only file and refuses writes when full; a cache-only
  Redis lets older keys give way and keeps nothing on disk.
- **Outside access**: a Redis is on the host only until it is opened. **Outside Access** gives it a port of its own,
  the first free one from `REDIS_PUBLIC_PORT_BASE` (26379), with TLS only, for a list of addresses or networks. The
  port guard's rule is written before the port is published, and goes when the port is closed. Opening needs
  `PUBLIC_HOST`, the name clients check the certificate against.
- **A new limit** restarts the Redis, so its connections drop for a few seconds. A durable Redis's data must fit in
  60% of the new limit, so it can load again with room beside it ("the Redis holds 42 MB and needs a limit of at least
  71 MB; nothing was changed"). If the Redis does not start with the new limit, it gets the old one back.

## Projects

A project is an application's share of the host: on each engine it gets a database and an account of its own, named
after the project (dashes become underscores), and a Redis of its own if it asks for one. The registry is on the host,
in `/data/managed-mysql/projects/<name>/`, `/data/managed-postgresql/projects/<name>/` and `/data/redis/<name>/`:
`project.conf`, the password (root-only) and `connection.env`.

- **Names** have 2 to 24 lower-case letters, digits and dashes, start with a letter, and are not reserved.
- **Tenant prefix** (MySQL, optional): the project may also create databases whose names start with the prefix,
  for example `shop_t_acme`, one per tenant. A prefix may not cover another project's database or an existing one,
  nor a system schema: `performance_` and `information_` are refused, since the project's rights on its prefix would
  reach `performance_schema` or `information_schema`.
- **PostgreSQL options**: extensions from a fixed list (created in the project's database; the role cannot add
  others), and a connection limit, at most what the server takes in all. The project's role owns its database and may
  create roles of its own, which can reach the project's database only.
- **Redis options**: a memory limit (10 MB to 999,999 MB; empty for `REDIS_MEMORY_MB`) and **Cache Only**. The check
  says how many more of that size fit in the memory the capacity plan leaves for Redis, or warns when it does not fit.
- **New names only**: a new project's account and PostgreSQL role are always created, never adopted. If something
  else created the name in the meantime (another project's role may create roles), the creation fails, the
  project's registry entry is removed, and nothing is taken over. The MySQL procedures end any open transaction
  before they read, and claim a name only after its `CREATE USER` succeeded.
- **Accounts** of MySQL and PostgreSQL connect over TLS only, have every data and schema privilege on their own
  databases, and nothing on the others or on the server.
- **Self-test**: after a project is created and on **Test**, the agent connects as the project's account from a
  container on the `databases` network, as an application does. The account must reach its own database and must be
  refused everything else: other projects' databases, the system schemas or databases, account management beyond its
  own, the superuser over the network, and connections without TLS. A Redis must answer over TLS and plain inside the
  network, and refuse a wrong password, no password, the administrative commands and the other projects' passwords.
  Every refusal must be a privilege, authentication or transport error; any other answer fails the test.
- **New Password** gives the account a new password at once. The project's name must be typed to confirm it, in the
  web UI and again on the host. Applications that use the old password cannot connect until they get the new one.
- **Delete** removes the project from one engine. What goes with it is stored first as a safety copy, a backup run
  named `<time>-safety`, and nothing is removed when the copy fails. A PostgreSQL project's role and database always
  go, and so does a Redis with its data. A MySQL project's account goes; its databases stay unless **Also Delete the
  Databases** is ticked. The project's name and the user's password confirm it. A safety copy needs the backup key and
  is written to this server, or to S3 when backups go only there; it is kept for `BACKUP_SERVER_DAYS` days.

## Backups

A backup run is `coolify-dbhost backup run`, daily on its timer. Backups are on when
`BACKUP_LOCAL_ENABLED` (a repository in `BACKUP_DIR` on the server) or `BACKUP_S3_ENABLED` (a repository in S3) is
set. With both, a run writes to the server, then copies the backup to S3.

- **One repository per host.** Give each host its own `BACKUP_S3_PREFIX` (or bucket) and `BACKUP_DIR`. Every
  snapshot carries the host name `coolify-dbhost` and the tag `server:ID` of the server that wrote it, and a run and
  **Copy to S3 Now** refuse a repository that holds another server's backups. **Copy to S3 Now** also needs a backup
  on this server to copy. In a nightly run, a copy that fails leaves the backup on the server, and the run reports
  that it did not reach S3.
- **The backup key**: every backup, and PostgreSQL's WAL archive, is encrypted with `/etc/coolify-dbhost/backup.key`
  (root, mode 0400), generated once on the server. coolify-rs never reads, shows or stores it. A backup cannot be
  restored without it, on the server or from S3, so the setup's **Backup Key** step and the Backups page explain how to
  copy it over SSH. **I Have Saved It** records that a copy exists elsewhere; until then the Overview says so.
- **Repositories**: each restic command runs in its own container from `coolify-dbhost/restic:0.20.0`, read-only and
  without a network unless it talks to S3. A repository names the server that writes to it, and a run refuses one
  that another server writes to.
- **A run** stores, as parts of one backup: the host's keys, certificates and configuration; MySQL as one consistent
  dump and its accounts apart; each PostgreSQL database as a dump, and its roles; each Redis's files. PostgreSQL also
  gets a physical backup with pgBackRest, full on `POSTGRES_FULL_BACKUP_WEEKDAY` or when the repository has none, and
  differential otherwise. A part that fails is listed and the run is **Partial**; the other parts are still stored.
  The MySQL dump is checked as it is stored: a dump that a restore would refuse fails here and is not kept. The usual
  cause is a stored routine, trigger or event holding a `-- Current Database:` line, which the restore would read
  as the start of another database's section; the error names that line and the database it sits in.
  A MySQL database whose name has a line break or starts with a dash is left out of the dump, with a warning in the
  run's log; copy it to a database with a plain name to back it up.
- **When**: `coolify-dbhost-backup.timer` at `BACKUP_ONCALENDAR`, catching up after the server was off. A setup with
  no recent backup starts one at once.
- **Retention**: after a complete run that reached every target, the oldest runs go: every run of the last 48 hours
  stays, then the newest complete run of each day up to `BACKUP_SERVER_DAYS` (`BACKUP_S3_DAYS` in S3), and safety
  copies for those days. Days count from the newest backup, so nothing is removed once backups stop working. Before
  a run, the oldest runs on the server go until `BACKUP_MIN_FREE_PERCENT` of its disk is free, keeping the newest (the
  newest three without S3). With less than 2 GB free, no backup is made.
- **The check**: `coolify-dbhost-backup-verify.timer`, on Wednesdays at 04:30 UTC, and **Check Backups**.
  `restic check` reads a seventh of the server's repository each week, so all of it in seven weeks, and a sample of
  the one in S3. Then one database of the backup is restored into a scratch container without a network, and
  pgBackRest checks the WAL archive and recovers PostgreSQL to a recent moment in another scratch container.
- **Recovery to a point in time**: PostgreSQL to any moment its physical backups and WAL archive cover, per
  repository; MySQL to any moment since the oldest backup its binary logs still reach.

The **Backups** page shows the recovery timeline (each band with a sentence, so nothing depends on seeing it), the
last backup and check, where backups go, when the next backup and check run (as systemd scheduled them, in your time
zone), and every backup with its parts. Owners and admins can **Back Up Now**, **Check Backups**, **Copy to S3 Now**
and **Free Up Space**, which asks first because it removes backups. Each is a task. **Restore…** opens the Restore
page; **Restore to a Point in Time…** opens it with the newest restorable moment chosen; each part of a backup has a
**Restore** button that opens it with that part and that backup chosen.

## Restore

A restore is `coolify-dbhost restore`. It takes one part of a backup, or more:

| Part | What it replaces | Confirmation |
|---|---|---|
| `managed-mysql/DB` | One MySQL database | The database's name |
| `managed-mysql` | Every MySQL database of the backup; the others stay. **Also restore the projects' accounts** (`--with-accounts`) brings back their accounts and the passwords they had | `RESTORE ALL` |
| `managed-postgresql/DB` | One PostgreSQL database | The database's name |
| `managed-postgresql` | The whole PostgreSQL server, from the physical backups and the WAL archive | `RESTORE POSTGRESQL` |
| `redis/NAME` | A project's Redis | The project's name |
| Everything | For a server that lost its data: every MySQL database of the backup with the projects' accounts, the PostgreSQL databases that are missing (those that exist stay), and every Redis of the backup. A part that fails does not stop the others | `EVERYTHING` |

- **From**: a backup (`--run`, and `--from server` or `s3`; without `--from` every repository is searched, S3 first
  when it is the primary target), the newest backup by default, or a point in time (`--until 'YYYY-MM-DD HH:MM:SS'`,
  UTC). A MySQL database goes to a point in time from the newest plain backup before it, then replays the binary
  logs up to that second. A PostgreSQL database is recovered with pgBackRest into a scratch server without a network,
  and dumped from there. The whole PostgreSQL server goes to a point in time, or to the end of the archive
  (`--until latest`), with pgBackRest in place. Redis, every MySQL database and Everything restore a backup only.
  A restore that coolify-rs starts always names its source: a
  backup with the place it is kept (`run` and `from`), or a point in time (`until`) for a database or the whole
  PostgreSQL server; a point in time with a `from` but no backup is refused. Only `coolify-dbhost restore` on the
  server keeps the defaults above.
- **Into**: in place, or beside the original under a new name (`--as`, a single database only). A MySQL database
  restored from a chosen backup can also roll forward to a point in time (`--run` and `--until`).
- **Safety copies**: before a database or a Redis is replaced, its present state is stored as a backup run
  `<time>-safety`. If the copy cannot be made, nothing changes; if the restore then fails, the copy is put back. The
  whole PostgreSQL server is not copied: its data directory is moved aside to `data.before-<time>` on the server.
  Afterwards the task names its safety copies, and **Restore Safety Copy** (in the task's sheet, and on the task in
  Activity) opens the Restore page with that copy chosen, which undoes the restore. A restore of Everything also names
  the parts that failed.
- **How it loads**: a backup of the host loads into MySQL as `dbhost_restore`, which holds rights on the target
  database only while the load runs, so it cannot reach another database. PostgreSQL loads into a new database as the project's role and takes
  the name only when everything succeeded. A Redis is restored beside its data and swapped in while it is stopped.
- A restore in place of a single database leaves older backups unable to start a recovery of that database to a point
  in time; the log says so, and **Back Up Now** starts a new period.

The **Restore** page (in the server menu under Database Host, owners and admins) goes through five steps: **What**
(the parts the host lists for the newest backup, or for the backup it was opened with; each MySQL database of a full
dump is a part of its own), **From** (a backup, the one the parts come from at first, or a moment within the
restorable period, in your time zone), **Into**, **Review** (the host says what is replaced, the safety copy, how long
it may take, and how to undo it) and **Confirm** (the confirmation above and your password). On the Backups page, a
part's **Restore** opens the page with that part and backup chosen; **Restore…** beside the MySQL full dump opens it
at What, with that backup's databases. The task's sheet then
follows the restore. If coolify-rs restarts in the middle, it follows the task again where it stopped, and the undo is
kept with the task.

## Export and import

- **Export** (a project's "…" menu on the Databases page, or `coolify-dbhost project export`) writes a dump of one
  MySQL or PostgreSQL database: gzipped SQL without `USE` for MySQL (`.sql.gz`), the custom format for PostgreSQL
  (`.pgdump`). The file is written beside and renamed at the end, mode 0600, into `/var/lib/coolify-dbhost/exports`
  (mode 0700), named `<database>-<engine>-<time>.<ext>`. When the task ends, its sheet offers **Download**, which
  streams the file from the server through coolify-rs; the download is audited (`export_download`). The task on the
  Activity page offers it too.
- **Import** uploads a dump in chunks into `/var/lib/coolify-dbhost/imports` on the server and loads it into the
  project's database, or a database of its tenant prefix, which is created when it does not exist. The name typed
  confirms it; unlike a restore, an import asks for no password. It changes one database, which an owner or admin has
  just chosen and uploaded a dump for, and it cannot lose data: an existing database is kept in a safety copy first,
  as for a restore, a failed import puts it back, and Restore Safety Copy undoes a finished one. MySQL
  takes SQL of one database (also a `mysqldump --databases` of it, or one with GTID lines); PostgreSQL takes the custom
  format only (`pg_dump --format=custom`, gzipped or not). A dump of two databases, of the other engine, or one that switches to another database is
  refused, and the upload is removed whether the import succeeds or not.
- **As whom an import loads**: the dump is not the host's own, so it loads as the project's account over verified
  TLS, as the application signs in (PostgreSQL as the project's role). Its routines, views, triggers and events belong
  to that account. MySQL refuses a dump that names another definer, replays a binary log, or writes into another
  project's database, and, with **Require a Primary Key** on, a table without a primary key.

## Health checks and alerts

The monitoring component installs the health checks (`coolify-dbhost watchdog`, every 5 minutes on its timer) and the
alerts (`coolify-dbhost alert`, which every unit's `OnFailure=` runs).

- **Alerts** go to `ALERT_WEBHOOK_URL`, an https URL (a secret: coolify-rs never stores or shows it). Discord, Slack
  and Telegram (with `ALERT_TELEGRAM_CHAT_ID`) get their own message format; any other URL gets JSON:
  `{severity, host, title, body, text}`. The severity is `critical`, `warning`, `info` or `recovered`, and the host is
  `ALERT_HOST_LABEL`, or the server's name. curl reads the URL and the message on its standard input, never from its
  command line. Without a webhook, alerts are only written to the journal. When the receiver changes, the component
  sends it a test message, so a wrong URL shows at once; **Send Test Alert** on the Overview sends another.
- **The checks** (`coolify-dbhost-watchdog.timer`, three minutes after boot and every five minutes): ufw and the port
  guard; Docker; every container the host expects, and containers that keep restarting; MySQL and PostgreSQL (that
  they answer queries, and their connections against `WATCHDOG_CONNECTION_PERCENT` of the limit), PostgreSQL's WAL
  archive (its age against `WATCHDOG_WAL_ARCHIVE_MAX_AGE_MINUTES`, its queue, and WAL that pgBackRest dropped); each
  Redis's registry entry and memory; memory against `WATCHDOG_MEMORY_PERCENT`, and processes the kernel stopped
  because memory ran out; the disks and inodes; the last backup against `WATCHDOG_BACKUP_MAX_AGE_HOURS` (and backups
  that are off, or a Redis a stopped backup left paused); the server's certificates; the scheduled jobs; the backup
  key without a confirmed copy; and a restart that security updates need.
- **The disk**: at `WATCHDOG_DISK_PRUNE_PERCENT` (80%) the checks clean up as the maintenance window does and let old
  backups on the server go (the newest and the copies in S3 stay), then warn if that was not enough. At
  `WATCHDOG_DISK_CRITICAL_PERCENT` (92%) they also purge MySQL's binary logs older than a day, but only when a backup
  succeeded in the last 26 hours, and the alert is critical.
- **When an alert is sent**: a problem is counted at every check that finds it. Problems that can pass on their own
  (a container that is stopped or restarting, memory, an engine that does not answer or has many connections, a Redis
  near its limit or paused) alert at the second check in a row, the others at the first. While it lasts, it is sent
  again every `ALERT_REMIND_HOURS` (a full disk every hour). When a check finds it gone, a `recovered` message
  follows, and only for a problem that was sent. The state lives in `/var/lib/coolify-dbhost/alerts`, one file per problem.
- **A failed unit**: the backup, the backup check and the maintenance window start `coolify-dbhost-alert@` when they
  fail, which sends a critical alert with the agent's errors and warnings from that run.
- `BACKUP_NOTIFY_SUCCESS` also sends an `info` message after each complete backup that reached every target.
- The journal is kept across reboots, for a month and at most 1 GB, because the checks read it for stopped
  processes.

The **Overview** lists the open problems under **Health Checks**, with their severity (the one they were raised
with: a disk is a warning at 80% and critical at 92%) and when the checks last ran. While problems are open, a notice
at the top names them.

## Maintenance window

The window is `coolify-dbhost maintenance`, at `MAINTENANCE_ONCALENDAR` (Sundays at 03:30 UTC by default),
and not caught up after the server was off. While it runs, the health checks leave the containers alone.

1. **MySQL**: `mysqlcheck` of every table; the binary logs older than `MYSQL_BINLOG_EXPIRE_SECONDS` purged and the
   slow log rotated (kept for `MAINTENANCE_SLOWLOG_KEEP_DAYS`); with `MAINTENANCE_PULL_PATCHES`, the patch image of the same version pulled;
   then a restart when one is due.
2. **PostgreSQL**: `pgbackrest check`; the patch image pulled and the image built again; then a restart when one is
   due, after a `CHECKPOINT`, waiting up to 15 minutes for long transactions to end.
3. **Redis**: the patch image pulled; a Redis on an older image, or one that waits for a restart, is created again
   (a cache even without a recent backup, since it starts empty anyway).
4. **Certificates**: the server certificates renewed when they expire within 45 days; the CA checked.
5. **Cleanup**: Docker's unused images and build cache, the package cache, the journal past 30 days, old logs and crash
   reports, exports older than 7 days, uploads older than a day, the restic cache, task logs older than 14 days, the
   data directories a restore set aside more than 7 days ago, and `fstrim`.

**When a restart happens**: `MAINTENANCE_RESTART` is `auto` (when a changed configuration or a new patch image waits for
one), `always` (every week) or `never` (a waiting restart is only reported). A restart is skipped when an earlier step
found a problem, or when no backup succeeded in the last `WATCHDOG_BACKUP_MAX_AGE_HOURS`; it then waits for the next
window. A container that is not healthy after its restart raises a critical alert. A window that found problems
sends a warning that lists them and fails, so its unit's alert names it too.

A change that needs a restart waits for the window unless it is applied at once. The Overview shows **A restart is
waiting** with **Apply Now** for MySQL, for PostgreSQL, and once for every Redis that waits, which runs that
component again and restarts now (the component with `apply_now`). `coolify-dbhost deploy … --apply-now` does the
same on the server. **Run Again** in Settings runs a component without restarting, so its restart still waits.

## Recovering a lost host

When a host's server is lost, **Recover Database Host** (on Database Hosts, or **Recover Here** on a new server's
Database Host tab) brings it back on a new, empty server from its backups in S3. Owners and admins only. The page has
six steps, and nothing on the new server changes before the last one:

1. **Server**: a server that qualifies for a new host (see [Which servers qualify](#which-servers-qualify)). It must
   hold no MySQL or PostgreSQL data.
2. **Check**: the server check, which installs the agent.
3. **Backups in S3**: the lost host's S3 settings (endpoint, region, bucket, folder, access key and secret key) and
   its backup key, the one line of `backup.key` you saved. The agent fetches the backup program if it has to, and
   reads the list of backups with them (`recover_runs`). A wrong key says so at the field, as does a folder without
   backups or an endpoint the server cannot reach. The key's copy for the read lives in `/run` and is removed after it.
4. **Choose Backup**: the backups, newest first, without safety copies. The newest complete one is chosen. A backup
   without its files part (keys, certificates, settings) cannot be chosen.
5. **Review**: what the recovery does, and your password.
6. **Recover**: the task (`recover`) and its log.

The recovery:

1. writes the S3 settings and the key, and checks and hardens the server as a setup does;
2. restores the lost host's files from the backup: `/etc/coolify-dbhost` with its `host.env`, the certificates, the
   projects' registries and passwords, and the Docker registry logins. The lost host's settings become this server's.
   The S3 settings you entered win over the restored ones, and coolify-rs's address is added to the SSH and fail2ban
   allowances;
3. hardens the server again with the restored settings;
4. starts MySQL and Redis. PostgreSQL starts from its physical backup (pgBackRest), to the end of the WAL archive when
   the backup is the newest and to the backup's time otherwise;
5. restores the backup's parts: the MySQL server with its accounts, the PostgreSQL databases the physical backup did not
   bring, and every Redis;
6. runs MySQL and PostgreSQL again for the projects, then the backups and the health checks.

A recovery that stops keeps its place in `/var/lib/coolify-dbhost/recover-in-progress`: **Recover Again** goes on
from the same backup, and does not overwrite the restored settings with the ones you entered. Once it has succeeded,
the host is Ready, and a second recovery onto it is refused.

The new server takes over the lost host's public host name (`PUBLIC_HOST`) and its certificates. Point the name at the
new server's address, and keep the lost server off: two hosts would back up into the same place. Then forget the lost
host in coolify-rs (see [Removing a host](#removing-a-host)).

The S3 secret and the backup key travel to the server in the request, as every secret does. coolify-rs does not store
them, and the task's summary names only the secrets that were sent.

On the server, as root, `coolify-dbhost recover [RUN] [--from s3|server] [--skip-hardening] [--yes]` runs the same
recovery. `host.env` (with at least the S3 settings) and the backup key in `/etc/coolify-dbhost/backup.key` must be in
place first. `--from server` recovers from a copy of the lost server's backup directory (`BACKUP_DIR`, by default
`/var/backups/coolify-dbhost`) instead of S3. The agent lab recovers that way.

## Updating the agent

Each coolify-rs carries its own builds of the agent and remembers which one it installed on each host. After an
upgrade of coolify-rs, a host whose agent is another build shows **Agent outdated**. Its pages wait: only the tasks,
their logs and the agent's own information still work, and the Overview shows what was read last. **Update Agent** on
the Overview (owners and admins) installs the build this coolify-rs ships, with its SHA-256 checked on the server, and
runs every component with it (`agent_update`). The databases keep running. A restart that a component needs waits for
the maintenance window, as with **Run Again**.

## Removing a host

**Remove Database Host**, at the bottom of the host's Settings (owners and admins), stops coolify-rs from managing the
server. It asks for the server's name and your password, and runs a task (`remove`) on the server:

- the databases keep running, with their data, accounts and certificates;
- by default the timers keep running too: the host goes on backing itself up, checking its health and holding its
  maintenance window, and the agent stays for them and for its command line;
- **Stop the Timers** stops the backups, the health checks and the maintenance window;
- **Also Remove the Agent** stops the timers and removes the agent's units and the port guard. coolify-rs deletes the
  agent itself once it has read the end of the task. It is refused while a container publishes a port beyond the
  server, because only the port guard keeps that port closed to everyone but its allowed sources.

When the task has succeeded, coolify-rs forgets the host and what it read from it. The tasks stay in Activity until
they expire. The server is an ordinary server in coolify-rs again: the guards no longer hold, so it can be deleted, or
take resources. Its databases still listen on their ports.

**Forget Host** is for a server that is gone for good, as after a recovery, or for a host whose setup
failed: coolify-rs drops its records of the host without reaching the server, and the audit log keeps who did it. It
asks for the server's name and your password, and is refused while a task changes the host. A host whose setup failed
offers only this.

A removed host is not added again: the server check passes, but its setup is refused, because the server still is a
database host. To manage its databases in coolify-rs again, recover its backups onto a new server.

## Connecting applications

**Connection** shows a project's details: the public host and port when other servers may connect (only from the
trusted addresses in Settings), the values for containers on the host itself (attached to the `databases` network),
the CA certificate to verify the server with, and the whole `connection.env`. A Redis that was opened shows its
public `rediss://` URL; MySQL and PostgreSQL show the public host and port when their trusted addresses are set. The password is masked until you show
it. coolify-rs reads the details from the host each time, never stores them, answers with `Cache-Control: no-store`,
and records in the audit log who viewed them.

## The lockout guard

Before the hardening changes ufw or sshd, the agent saves their files and starts a systemd timer that puts them back
after 120 seconds. After the change the task waits for coolify-rs to open a new connection: every `rpc` confirms
the change. While an `enroll`, `module` or `settings_set` task runs, coolify-rs calls the agent every 20 seconds for
that reason. Without a confirmation the task puts the files back itself and fails, and if the task dies, the timer
does it. The Overview then says which change was undone, until the next hardening succeeds.

## The host's pages

**Database Hosts** lists the team's hosts: the server and its address, the engines with their versions (and how many
Redis), the host's state with the number of open health problems, the age of the last backup (or that backups are
off), and the next maintenance window. The figures are from the last overview coolify-rs read, and the list follows
each minute's reading. A row whose server could not be reached says so, with how old its figures are, and makes no
claim about the host's health. A reading that worked but is old (the host is in a state coolify-rs does not read every
minute, such as an outdated agent) says how old it is. A host never read yet shows only its state. Backups off and no
backup yet are marked as warnings. Below 1280 pixels the engines and the last backup read as lines under the server's
name, and on a phone the state does too.

The server menu's **Database Host** has, for a host:

- **Databases**: one row per project and engine, with the state of its container, its size and who may reach it.
  **Show All Databases** lists every database on the host and the project it belongs to (a project's own, a tenant,
  or none). Owners and admins create projects (**New Project**, checked as you type), open **Connection**, run
  **Test**, give a project a **New Password**, and **Delete** it. A Redis also has **Memory Limit** and **Outside Access** in its
  "..." menu; for MySQL and PostgreSQL, Outside Access leads to the trusted addresses in Settings, and **Export** and
  **Import…** are there (see [Export and import](#export-and-import)). Every member can **Download CA Certificate**, the
  certificate clients verify the servers with. coolify-rs asks the server for it, so the button is there while the
  server can be reached, and a failure says why on the page.
- **Overview**: what needs attention first (a change the lockout guard undid, open health problems, a restart that
  waits for the maintenance window with **Apply Now**, a restart the updates need, health checks or backups off, a
  backup key without a confirmed copy, figures that are not live), then the recovery timeline, memory, disk, load and
  uptime, **Engines** (MySQL and PostgreSQL with their version, health and connections against `max_connections`; the
  Redis with how many are healthy), **Health Checks** (the open problems, when the checks and the maintenance window
  ran and run next, and **Send Test Alert**), **Schedule** (each timer: on or off, its next run, its last run and
  whether that failed; a host with no timer on says that nothing runs on its own), the capacity plan, the port guard,
  and **Containers** (each container of the host with its state, Docker's own status line and its image; the agent
  reads the health check's verdict from that line).
- **Backups**: see [Backups](#backups).
- **Restore**: see [Restore](#restore).
- **Settings**: the form of step 3. The keys that cannot change after setup are read-only. A secret is never shown:
  it says it is set, and can be replaced or removed. As you type, the agent says which components a save runs again.
  **Save** runs them as one task (`settings_set`). **Run Again** runs one component with the saved settings. At the bottom, **Remove Database Host** and **Forget Host** (see
  [Removing a host](#removing-a-host)).
- **Firewall**: the port guard for IPv4 and IPv6, who may reach each engine (changed in Settings), the rules added
  here, and every port a container publishes with who can reach it. **Add Rule** opens a published port to a list of
  addresses or networks; **Close Port** removes its rules. Both are tasks.
- **Activity**: every task with who started it (coolify-rs itself for a task nobody started), its state and its log.
  The list filters by state (in progress, succeeded, failed) and by task. A task's log can be copied, as shown, or
  downloaded whole as a text file; a download that fails says why.

coolify-rs reads each Ready or Degraded host's overview every 60 seconds, so the list, the Overview and the host's
state stay current without a page open. A host it cannot reach becomes Degraded; one that answers again becomes
Ready.

Outside Ready and Degraded the pages wait, and the Overview says why: the setup or a recovery is running, the agent
is being updated (**Update Agent** when it is outdated), or the host is being removed. Members see these pages; owners
and admins change them. coolify-rs stores every reading. When the server cannot be
reached, the pages show the last reading and its age, and nothing can be changed.

## The port guard

Docker publishes container ports in its own iptables chains, past ufw. The guard (`coolify-dbhost-firewall.service`)
adds a chain to `DOCKER-USER`, for IPv4 and IPv6, that drops new connections to published ports from outside, except
through the trusted interfaces (`FIREWALL_TRUSTED_INTERFACES`), from the engines' allowed addresses, and from the
rules added on the Firewall page (`/etc/coolify-dbhost/firewall.rules`). Docker does not start without the guard,
and every Docker start applies it again.

On a shared host the guard returns everything it does not guard to Docker's chains. For each guarded port (an
engine's public port, or a port of the Firewall page's rules), connections from its allowed sources pass and the rest
are dropped; the proxy's and the applications' ports are left to Docker's own rules. Whatever comes from outside into
the agent's own network (`databases`) without passing a published port, such as a packet a neighbour routes straight
to a container's address, is dropped as well: a dedicated host's last rule does that, a shared host's returns. The
guard takes the network's subnets from Docker and keeps them in `/var/lib/coolify-dbhost/own-networks` for when Docker
is down, as at boot. Docker only wants the guard's unit there, and a failed re-apply after a Docker start does not stop
Docker.

## The agent on the server

An operator with SSH access can use the agent directly, as root:

| Command | What it does |
|---|---|
| `coolify-dbhost version` | The version and protocol. |
| `coolify-dbhost preflight` | The server check with the current settings; changes nothing. |
| `coolify-dbhost deploy <component> [--apply-now]` | Runs a component again (`preflight`, `harden`, `mysql`, `postgresql`, `redis`, `backups`, `monitoring`). With `--apply-now`, a restart that MySQL, PostgreSQL or a Redis needs happens at once. |
| `coolify-dbhost project list [--all] [--json]` | The projects and their databases; `--all` lists every database on the host. |
| `coolify-dbhost project create NAME [ENGINE...] [--prefix PREFIX] [--extensions A,B] [--connections N] [--memory MB] [--cache]` | Creates a project (MySQL when no engine is given), then tests its account. |
| `coolify-dbhost project show NAME [ENGINE]` | Prints the project's `connection.env`, password included. |
| `coolify-dbhost project test NAME [ENGINE]`, `rotate NAME [ENGINE]` | The self-test, or a new password. |
| `coolify-dbhost project allow NAME SOURCE... [--port PORT]`, `deny NAME` | Opens the project's Redis to these addresses with TLS, or closes it again. |
| `coolify-dbhost project resize NAME MB` | A new memory limit for the project's Redis. |
| `coolify-dbhost project delete NAME ENGINE [--drop] [--yes]` | Deletes the project from one engine after a safety copy. `--drop` also drops a MySQL project's databases, and is required for a Redis. Asks for the name unless `--yes`. |
| `coolify-dbhost project export NAME [--engine E] [--to FILE\|-]` | A dump of the project's database, into the exports directory by default. `-` writes it to standard output, never to a terminal. |
| `coolify-dbhost project import NAME FILE\|- [--engine E] [--yes]` | Loads a dump into the project's database (or one of its tenant prefix), after a safety copy. |
| `coolify-dbhost restore ITEM [--run RUN] [--from server\|s3] [--as NEW] [--until TIME\|latest] [--with-accounts] [--yes]` | A restore, as in [Restore](#restore). `ITEM` is `managed-mysql`, `managed-mysql/DB`, `managed-postgresql`, `managed-postgresql/DB` or `redis/NAME`. Shows the review and asks for the confirmation unless `--yes`. |
| `coolify-dbhost restore --everything [--run RUN] [--from server\|s3] [--yes]` | Every part of a backup. |
| `coolify-dbhost recover [RUN] [--from s3\|server] [--skip-hardening] [--yes]` | Recovers a lost host onto this new server, as in [Recovering a lost host](#recovering-a-lost-host). `host.env` and the backup key must be in place. Asks for the word `recover` unless `--yes`. |
| `coolify-dbhost backup run`, `sync`, `free-space` | A backup now; a copy of the server's backups to S3; old backups removed until enough of the disk is free. |
| `coolify-dbhost backup list [--json]`, `show [RUN\|latest] [--json]`, `pitr [--json]` | The backups, one backup's parts, and the restorable periods. |
| `coolify-dbhost backup verify [RUN]` | The check and the test restore. |
| `coolify-dbhost backup unpause` | Lets go of a Redis a stopped backup left paused (the backup unit runs it after every run). |
| `coolify-dbhost status` | The host at a glance: the containers, the timers, the server certificates, the firewall, the projects, the restorable period, the newest backups, the restarts that wait and the health checks. Changes nothing. |
| `coolify-dbhost capacity [--json]` | The memory and disk plan. |
| `coolify-dbhost firewall list` | Published ports and who can reach them. |
| `coolify-dbhost firewall allow PORT[/udp] SOURCE...`, `deny PORT[/udp]` | Opens or closes a published port. |
| `coolify-dbhost firewall apply`, `status`, `remove` | The port guard. |
| `coolify-dbhost watchdog [run]`, `status [--json]` | The health checks now (a second run while one runs does nothing), or the open problems. |
| `coolify-dbhost maintenance [--skip-check] [--restart]` | The maintenance window now. `--skip-check` leaves out `mysqlcheck`; `--restart` restarts the engines whatever `MAINTENANCE_RESTART` says, still behind the guards. |
| `coolify-dbhost maintenance --certificates`, `--cleanup-only` | Only the certificates, or only the cleanup. |
| `coolify-dbhost alert test`, `alert unit NAME` | A test message; the alert for a failed unit (its `OnFailure=` runs it). |
| `coolify-dbhost job list`, `job status <id>` | The tasks and their logs. |
| `coolify-dbhost lockout rollback` | Puts back SSH and firewall settings nobody confirmed (the timer runs it). |

## Generated configuration

The agent's `my.cnf`, `postgresql.conf`, `pgbackrest.conf` and capacity plan are held to reference outputs.
`crates/coolify-dbhost/tests/golden.rs` compares them byte for byte with the files in `compat/dbhost/golden/`, and the
plan's JSON field by field with each case's `capacity.json`. The cases are a matrix of
30 machines (RAM 2, 4, 7.7, 16, 32 and 64 GB; 1 to 16 vCPU; 40, 150 and 640 GB of disk, all on auto) and configuration
fixtures (one engine or both, backups on the server, in S3 or both, fixed sizes). The same test compares a Redis's
configuration and Compose files, and a MySQL project's provisioning SQL, with `compat/dbhost/golden-render/`.

A reference output changes only in the commit that changes what a host gets, and the commit says why. A failing
comparison names the first line that differs and prints both files.

## Tasks

- Each task has the same id on the server and in coolify-rs. Its states are Queued, Waiting (for a lock another task
  holds), Running, Succeeded and Failed.
- coolify-rs copies the server's log as the task runs. After a dropped connection or a restart, the copy resumes
  where it stopped, so no line is lost or repeated.
- coolify-rs keeps at most 100,000 lines or 16 MiB of one task's log. Each line is cut to 4 KiB, and a NUL becomes
  U+FFFD. Past the limit it adds one line saying the log was cut, the task runs on, and the server keeps the whole log
  in `/var/lib/coolify-dbhost/jobs`. A log download is streamed and stops at 32 MiB.
- After a restart, coolify-rs follows every task it had not seen end. A task the server never received ends as Failed:
  "The task stopped without finishing."
- If a server stays unreachable, coolify-rs stops following after 12 tries in a row. Opening the server's Activity
  starts it again.
- A server has at most 10 tasks that have not ended. Tasks and their logs are kept for 14 days, on the server and in
  coolify-rs.

## Guards

Once the schema exists, a server that is a database host refuses the following. This holds whether the feature is on
or off. A shared host, on the server coolify-rs runs on, takes resources and keeps its proxy, and Coolify's image
cleanup runs there without the agent's images (its own `coolify-dbhost/...` builds and the images it pulls); the
other guards hold for it too:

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
| `GET /ui/database-hosts` | members | `{hosts: [...], admin}`. Each host has `summary`: `{observed_at, live, stale, engines: [{engine, version, health, instances}], problems, backups: {on, last}, next_window}` from the last overview; `live` is `null` before any read and `false` after a failed one, and `stale` marks a reading older than three minutes or of a host the poller does not read |
| `GET /ui/database-hosts/eligible-servers` | owners and admins | `{servers: [{uuid, name, ip, eligible, reasons}]}` |
| `POST /ui/database-hosts/preflight` `{server}` | owners and admins | 202 `{job}`. 422 with `reasons` if the server does not qualify, 409 at 10 unfinished tasks, 503 without agent builds |
| `GET /ui/database-hosts/{server}/status` | members | `{host, eligible, reasons, admin}` |
| `GET /ui/database-hosts/{server}/jobs?page=&state=&action=` | members | `{jobs, total, page, per_page, actions}` (20 per page, newest first). Each job has `by`, the name (or email) of who started it, null for coolify-rs itself. `state` is `active`, `succeeded` or `failed`, `action` one of the agent's actions; anything else is 422. `actions` are the actions of the server's tasks, for the filter |
| `GET /ui/database-hosts/{server}/jobs/{id}?after=` | members | `{job, lines, next}`: up to 500 log lines after line `after` |
| `GET /ui/database-hosts/{server}/jobs/{id}/log` | members | The whole log as `text/plain`, one line per entry (time, level, part, message), as an attachment. 404 for another server's task |
| `GET /ui/database-hosts/{server}/ca.pem` | members | The host's CA certificate, `application/x-pem-file`, as an attachment. 404 before an engine made the CA, 502 when the server's answer is not a certificate |
| `GET /ui/database-hosts/form` | members | `{groups, fields}`: the settings form |
| `GET /ui/database-hosts/setup?server=` | owners and admins | `{facts, available, client, profile, values}`: the starting values of step 3 |
| `POST /ui/database-hosts/check` `{server, values, secrets}` | owners and admins | `{ok, changed, modules, resolved, capacity}`, or 422 with `errors` by key |
| `POST /ui/database-hosts` `{server, values, secrets, password}` | owners and admins | 202 `{job}`. 422 for a wrong password or invalid settings, 409 when the server is a host already |
| `POST /ui/database-hosts/recover/runs` `{server, values, secrets}` | owners and admins | `{runs: [{run, status, started, completed, server, files, latest}]}`, newest first. `values` are the five S3 settings; `secrets` hold `BACKUP_S3_SECRET_ACCESS_KEY` and `BACKUP_KEY`. 422 by field (a wrong key on `BACKUP_KEY`, no backups on `BACKUP_S3_PREFIX`), 409 when the server holds a host or its data |
| `POST /ui/database-hosts/recover` `{server, values, secrets, run, password}` | owners and admins | 202 `{job}` (`recover`). 422 for a wrong password, 409 when the server is a host already |
| `POST /ui/database-hosts/{server}/agent/update` | owners and admins | 202 `{job}` (`agent_update`). 409 while another task changes the host |
| `DELETE /ui/database-hosts/{server}` `{password, confirm, stop_timers, remove_agent}` | owners and admins | 202 `{job}` (`remove`). 422 for a wrong password, unless `confirm` is the server's name, or on `stop_timers` when `remove_agent` comes without it. With `{password, confirm, forget: true}`: 200 `{forgotten: true}`, without reaching the server; 409 while a task changes the host |
| `GET /ui/database-hosts/{server}/overview`, `/capacity`, `/settings`, `/firewall` | members | `{data, observed_at, live, error, host, admin}`. 404 for a server that is not a host, 502 when the server cannot be reached and nothing was read before |
| `POST /ui/database-hosts/{server}/settings/check` `{values, remove, secrets}` | owners and admins | As `check`, for a change of a host |
| `PATCH /ui/database-hosts/{server}/settings` `{values, remove, secrets}` | owners and admins | 202 `{job}` |
| `POST /ui/database-hosts/{server}/modules/{module}` `{apply_now?}` | owners and admins | 202 `{job}`. With `apply_now`, a restart that MySQL, PostgreSQL or a Redis needs happens at once; 422 on `apply_now` when it is not a boolean |
| `GET /ui/database-hosts/{server}/watchdog` | members | `{data: {open: [{key, title, severity, count, alerted}], last_run, maintenance}, observed_at, live, error, host, admin}`: the open problems |
| `POST /ui/database-hosts/{server}/alerts/test` | owners and admins | 202 `{job}` (`alert_test`). The task fails while no `ALERT_WEBHOOK_URL` is set |
| `GET /ui/database-hosts/{server}/firewall/servers` | owners and admins | `{servers}`: the team's other servers, for "Allow Servers" |
| `POST`, `DELETE /ui/database-hosts/{server}/firewall/rules` `{port, sources}` | owners and admins | 202 `{job}` |
| `GET /ui/database-hosts/{server}/databases?all=` | members | `{data: {rows, engines, available, all?}, observed_at, live, error, host, admin}`; `all=1` adds every database |
| `GET /ui/database-hosts/{server}/databases/{project}/{engine}` | owners and admins | The connection details, with `Cache-Control: no-store`. Audited as `database_show`. 404 for a project without a database on that engine |
| `POST /ui/database-hosts/{server}/projects/check` `{name, engines, prefix, extensions, connections, memory_mb, cache}` | owners and admins | The names a new project would get and, with Redis, `redis_room`; or 422 with `errors` by field |
| `POST /ui/database-hosts/{server}/projects` `{name, engines, prefix, extensions, connections, memory_mb, cache}` | owners and admins | 202 `{job}` (`database_create`) |
| `POST /ui/database-hosts/{server}/databases/{project}/{engine}/test` | owners and admins | 202 `{job}` (`database_test`) |
| `POST /ui/database-hosts/{server}/databases/{project}/{engine}/password` `{confirm}` | owners and admins | 202 `{job}` (`database_rotate`). 422 unless `confirm` is the project's name |
| `POST /ui/database-hosts/{server}/databases/{project}/redis/allow` `{sources, port?}` | owners and admins | 202 `{job}` (`database_allow`). 422 for an invalid or public source or a port other than the open one, 409 while `PUBLIC_HOST` is empty |
| `POST /ui/database-hosts/{server}/databases/{project}/redis/deny` | owners and admins | 202 `{job}` (`database_deny`) |
| `PATCH /ui/database-hosts/{server}/databases/{project}/redis/memory` `{memory_mb}` | owners and admins | 202 `{job}` (`database_resize`). 422 outside 10 to 999,999 MB, or when a durable Redis's data does not fit in 60% of it |
| `DELETE /ui/database-hosts/{server}/databases/{project}/{engine}` `{confirm, password, drop}` | owners and admins | 202 `{job}` (`database_delete`). 422 unless `confirm` is the project's name, or for a wrong password. `drop` matters for MySQL only |
| `GET /ui/database-hosts/{server}/backups`, `/backups/pitr` | members | `{data, observed_at, live, error, host, admin}`: the repositories with their backups and the backup status; the restorable periods |
| `GET /ui/database-hosts/{server}/backups/{run}` | members | `{backup, restorable}`: one backup's parts, sizes and errors, and what a restore can take from it (`[{item, source, size?}]`: its databases and Redis, each MySQL database of the full dump, every MySQL database, and `everything` last); `latest` is the newest. 404 "No backup found." |
| `POST /ui/database-hosts/{server}/backups/run`, `/verify` `{run?}`, `/sync`, `/free-space`, `/unpause` | owners and admins | 202 `{job}`. The agent refuses them while backups are off, and `sync` without both targets |
| `POST /ui/database-hosts/{server}/backups/key-saved` | owners and admins | 202 `{job}` (`key_saved`) |
| `POST /ui/database-hosts/{server}/restores/check` `{item, run?, from?, as?, until?, with_accounts?}` | owners and admins | `{spec, confirmation, review: {changes, safety, duration, undo, confirm}}`, or 422 with the field the host refuses. Neither `run` nor `until`: 422 on `run` "Choose a backup or a point in time."; a `run` without `from`: 422 on `from` "Say where the backup is stored: on this server or in S3."; a `run` that does not hold the part: 422 "That backup holds no …" |
| `POST /ui/database-hosts/{server}/restores` `{…, confirm, password}` | owners and admins | 202 `{job}` (`restore`). 422 "Type … to confirm." or for a wrong password. The task's `result.undo` lists its safety copies; `result.aside` is where a whole PostgreSQL server's data directory was kept, `result.failed` the parts of Everything that failed |
| `POST /ui/database-hosts/{server}/databases/{project}/{engine}/export` `{database}` | owners and admins | 202 `{job}` (`database_export`); its `result` names the file. 404 for a Redis |
| `GET /ui/database-hosts/{server}/exports/{file}` | owners and admins | The file, streamed, as an attachment with `Cache-Control: no-store`. Audited as `export_download`. 404 "There is no such export." |
| `POST /ui/database-hosts/{server}/imports/uploads` | owners and admins | Dropzone chunks of a dump (`.sql`, `.sql.gz`, `.gz`, `.dump`, `.pgdump`); the last one answers 201 `{upload, filename, size}` |
| `POST /ui/database-hosts/{server}/databases/{project}/{engine}/import` `{database, upload, confirm}` | owners and admins | 202 `{job}` (`database_import`). 422 unless `confirm` is the database's name, or without an upload |

A write to a host that is not Ready or Degraded answers 409 with the reason: its setup or recovery, an update or a
removal is running, or its agent is outdated. While the agent is outdated, reads other than the tasks answer with the
last reading, or 409, until **Update Agent**. Secrets go to the agent apart from the other settings and are never
stored or logged by coolify-rs.

## What coolify-rs stores

The `coolify_rs_dbhosts` schema has five tables:

- `hosts`: the enrollment, the host's state, and the SHA-256 of the agent coolify-rs installed last;
- `observations`: what coolify-rs last read from a host, without secrets (the connection details are never kept);
- `jobs`: the task records, with the byte offset in the server's log that has been copied, and what the task reported
  when it ended (the safety copies of a restore, the file of an export);
- `job_lines`: the copied log lines;
- `audit`: who started what, from which address.

The schema has no foreign key into Coolify's tables and changes none of them. Dropping it leaves Coolify's data as it
was. Database passwords, the backup key, the S3 secret and the webhook URL stay on the host. coolify-rs never stores
them.

## The SSH lab

`compat/dbhost/lab/ssh` is an Ubuntu 24.04 server in a container that coolify-rs reaches over SSH as root.
`crates/coolify-api/tests/database_hosts_ssh.rs` drives coolify-rs against it through the endpoints below:

1. It adds and validates the server, then checks and enrolls it.
2. It creates a project with MySQL, PostgreSQL and Redis and tests each database.
3. It backs up, then restores a MySQL database to a point in time and from the backup.
4. It exports, downloads, uploads and imports.
5. It changes a setting and updates an outdated agent.
6. It is restarted during a PostgreSQL point-in-time restore. The new coolify-rs must follow that task to its end.

`scripts/test.sh` starts the lab (`scripts/dbhost-lab-up.sh`) and runs the test only with `COOLIFY_RS_TEST_DBHOST=1`.
Its [README](../compat/dbhost/lab/ssh/README.md) lists what is real there and what only a real server checks.

## Building the agent

The agent is `apps/coolify-dbhost`, a static Linux binary for `x86_64-unknown-linux-musl` and
`aarch64-unknown-linux-musl`. Its protocol is `coolify-dbhost@<release>` (`coolify-dbhost@1.2.0` in 1.2.0), and builds are told apart by their SHA-256.

`make dbhost-agent` (or `scripts/dbhost-agent.sh <dir>`) builds both with the `dbhost-agent` profile and writes them,
with their `SHA256SUMS`, to `target/dbhost-agent`. The pinned toolchain has both targets, and they link with
`rust-lld` (`.cargo/config.toml`), so the build needs no C cross-compiler. The release image builds them the same
way and puts them in `/usr/share/coolify-rs/dbhost`, the default of `COOLIFY_RS_DBHOST_AGENTS`.
