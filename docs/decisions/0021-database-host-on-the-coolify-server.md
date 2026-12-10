# ADR 0021: A database host on the coolify-rs server

Status: accepted (2026-12-10); amends ADR 0016, section 3

## Context

ADR 0016 makes a database host a dedicated server: validated, managed as root, with no Coolify resources and no
Coolify proxy, and never the server coolify-rs runs on. That suits installations with a second server. An installation
with one server cannot use database hosts at all: the server it has runs coolify-rs, its proxy and its applications.

On the coolify-rs server, a database host as ADR 0016 builds it would break the installation:

- The port guard (`DB-GUARD`, first in `DOCKER-USER`) drops every published port it does not know, so 80, 443 and
  the dashboard become unreachable. The health checks put it back every five minutes.
- The hardening writes `daemon.json` and restarts dockerd, and upgrades packages, Docker's among them. Both restart
  coolify-rs and every application. Docker's unit then requires the agent's firewall unit, so Docker does not start
  without the agent.
- ufw, sshd, fail2ban, kernel parameters, earlyoom, swap, transparent huge pages, the time zone and journald change
  for the whole machine.
- The capacity plan gives MySQL, PostgreSQL and Redis the whole machine's memory.
- The maintenance cleanup prunes every stopped container that is not the agent's, and Coolify's build cache.
- Removing the host is always refused, because Coolify's proxy publishes ports.

## Decision

### 1. Two placements

A database host has a placement, `dedicated` or `shared`:

- **Dedicated** is ADR 0016 unchanged: a server of its own, with everything the agent sets up.
- **Shared** runs on the server coolify-rs runs on (Coolify's `localhost`, `Server::isLocalhost()`), beside
  coolify-rs, its proxy and its applications. Everything the agent does there is limited to its own containers,
  ports, files and timers.

The placement follows from the server. The coolify-rs server can only become a shared host and every other server only
a dedicated one, so coolify-rs does not store the placement: nothing in the `coolify_rs_dbhosts` schema changes,
which keeps ADR 0016's rule of a schema without an upgrade chain. The agent records it in `host.env` as
`HOST_PLACEMENT`, which coolify-rs sets at setup and recovery from the server and nobody can change afterwards.

### 2. What qualifies

The coolify-rs server qualifies as a shared host when it is validated with a pinned host key, managed as root, not a
build server and not in a Swarm. Its resources and its proxy stay. The other servers' rules are ADR 0016's.

### 3. What the agent does on a shared host

- **Port guard.** `DB-GUARD` guards only the agent's ports: the engines' public ports and the ports of its custom rules
  (the opened Redis). Their allowed sources pass, the rest of each guarded port is dropped, and whatever reaches the
  agent's own network from outside without a published port (routed straight to a container's address) is dropped
  too. Everything else returns to Docker's chains. Docker's unit only wants the agent's firewall unit, and a failed
  re-apply after a Docker start does not fail Docker.
- **Hardening** creates the agent's directories, reserves its local ports, installs only the tools it lacks without
  upgrading anything, checks Docker (27 or later, with Compose), installs the port guard and signs in to Docker Hub
  when a user is set. It does not touch `daemon.json`, Docker's packages, ufw, sshd, fail2ban, kernel parameters,
  earlyoom, swap, huge pages, the time zone, journald, apt's settings or the mode of `/data`. The settings that only
  configure those (`SERVER_TIMEZONE`, `APT_UPGRADE`, `SWAP_SIZE_MB`, `DOCKER_LIVE_RESTORE`, `SSH_ALLOWED_CIDRS`,
  `SSH_HARDENING`, `FAIL2BAN_IGNORE_IPS`, `DOCKER_ADDRESS_POOL_BASE`, `DOCKER_ADDRESS_POOL_SIZE`) are not offered,
  and setting one of them away from its default is refused.
- **Memory.** The databases are sized for `SHARED_MEMORY_PERCENT` of the memory (50 by default, 10 to 80), not for
  the whole machine. The rest is coolify-rs's, its database's, the proxy's and the applications'. The setting may be
  changed after setup and applies to MySQL and PostgreSQL. Like a dedicated host's, the engines have no hard memory
  limit: the budget sizes their buffers and caches.
- **Cleanup and health checks** prune and watch only the agent's own containers (label `coolify-dbhost.managed`). The
  build cache, the journal and the logs in `/var/log` are Coolify's and the server owner's. The health checks do not
  ask for ufw.
- **Removal** looks only at the agent's own published ports, so a shared host can always be removed.
- **Recovery** restores neither `/root/.docker/config.json` nor the mode of `/data`, and backups of a shared host do not
  carry that file.

The agent refuses a shared setup where no coolify-rs container runs, and a dedicated setup where one does.

### 4. coolify-rs on a shared host

The guards of ADR 0016 that protect a dedicated server from Coolify do not apply to a shared host: Coolify keeps
placing resources on it and keeps starting its proxy there. Deleting and transferring stay refused, as they are for
the coolify-rs server anyway, and Docker cleanup keeps volumes and networks, as on every database host. Coolify's image
cleanup, which a dedicated host limits to dangling images, keeps running for the applications on a shared host and
leaves the agent's images alone: its own builds (`coolify-dbhost/...`) and the images it pulls. The agent pulls an
image again when it needs one that is missing.

Applications on the same server reach the databases on the `databases` network, as ADR 0016 describes for containers
on a host. Other servers reach them through the public host and port with TLS, from their allowed addresses.

### 5. What a shared host gives up

A shared host fails with the server: coolify-rs, the applications and the databases go down together, and a restore
starts with reinstalling coolify-rs. Applications and databases compete for memory, CPU and disk. The agent hardens
only what is its own: the server's SSH, firewall and system settings stay as their owner keeps them. The web UI says
so before setup and before a recovery onto that server, and the capacity plan shows the databases' share next to the
server's whole memory; its disk plan names the disk as shared with Coolify and its applications.

## Rejected

- **A placement column in `coolify_rs_dbhosts.hosts`.** It would need an upgrade of the schema and would duplicate
  what the server already says.
- **A mode switch on the setup page.** The coolify-rs server can only be shared and the others only dedicated, so a
  choice would only offer combinations that are refused.
- **Running the dedicated hardening with exceptions.** Each step of it assumes the machine is the agent's. A short
  list of what a shared host does is easier to review than a long list of what it skips.
