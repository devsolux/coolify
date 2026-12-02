# Database hosts

A database host is a dedicated server that coolify-rs keeps for databases only. coolify-rs installs its agent,
`coolify-dbhost`, on the server and drives it from the web UI. The design is in
[ADR 0016](decisions/0016-database-hosts.md). Coolify has no database hosts: everything on this page is coolify-rs's own.

**Status: in development, off by default.** This release has the foundation: installing the agent, checking a
server, and the tasks with their logs. Enrolling a host, its configuration and the databases come in later
milestones. Until then, no server becomes a database host.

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
| Not a database host yet | It is already a database host. |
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
| `GET /ui/database-hosts/nav` | members | `{enabled, admin}` |
| `GET /ui/database-hosts` | members | `{hosts: [...], admin}` |
| `GET /ui/database-hosts/eligible-servers` | owners and admins | `{servers: [{uuid, name, ip, eligible, reasons}]}` |
| `POST /ui/database-hosts/preflight` `{server}` | owners and admins | 202 `{job}`. 422 with `reasons` if the server does not qualify, 409 at 10 unfinished tasks, 503 without agent builds |
| `GET /ui/database-hosts/{server}/status` | members | `{host, eligible, reasons, admin}` |
| `GET /ui/database-hosts/{server}/jobs?page=` | members | `{jobs, total, page, per_page}` (20 per page, newest first) |
| `GET /ui/database-hosts/{server}/jobs/{id}?after=` | members | `{job, lines, next}`: up to 500 log lines after line `after` |

## What coolify-rs stores

The `coolify_rs_dbhosts` schema has five tables:

- `hosts`: the enrollment;
- `observations`: what coolify-rs last read from a host, without secrets;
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
