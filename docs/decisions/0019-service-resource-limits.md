# ADR 0019: Default resource limits and capacity warnings for services

Status: accepted (2026-12-09)

## Context

Services (one-click services and Docker Compose services, the `services` table) run on the server they are
installed on, and nowhere else: every command of a service goes to `services.server_id`, and the API refuses a
destination of another server. What a service may use on that server is not bounded.

- Upstream gives applications and standalone databases CPU and memory limits (`limits_*` columns, the Resource
  Limits page). Services have no such columns and no such page. The only way to limit a service is to write
  `mem_limit`, `cpus`, `pids_limit` or `deploy.resources` into its Compose file.
- Of the 359 templates in `templates/service-templates-latest.json`, 4 set `mem_limit` and none set `cpus`. The
  others start without any limit.
- Memory is the dangerous one. A container that leaks memory grows until the kernel's OOM killer acts for the whole
  host, and it may kill the Coolify proxy, Sentinel, the Docker daemon or, on the Coolify host, coolify-rs itself.
  CPU is different: the kernel shares it between containers, so a busy container slows its neighbours but does not
  take them down. Unbounded process counts (a fork bomb, a runaway worker pool) exhaust the host's PIDs.
- A server's CPU count, memory and architecture are in `servers.server_metadata` (`cpus`, `memory_bytes`, `arch`),
  written by upstream's `gatherServerMetadata()` when a server is validated or refreshed. A server validated before
  that existed has none, and the values are as old as the last refresh.
- Templates carry `amd_only` and `arm_only`. Upstream only shows them; nothing compares them with the server.
- Behaving like upstream is the product. Anything here that upstream does not do must be off by default and
  documented in `docs/KNOWN_LIMITATIONS.md`.

Phase 1 (no change in behaviour) already landed: limits written in a Compose file reach the server byte for byte,
as upstream's, proven by the `resource-limits` and `openwa-with-postgresql-and-redis` cases of
`crates/coolify-jobs/tests/service_parser.rs`.

## Decision

### 1. Off by default, one switch, environment configuration

`COOLIFY_RS_SERVICE_LIMITS=on` turns on everything in this ADR. It is an environment variable, like
`COOLIFY_RS_DATABASE_HOSTS` (ADR 0016). While it is off, the bytes written to the server, the commands sent and
everything the API and the UI show are upstream's.

| Variable | Default | Meaning |
| --- | --- | --- |
| `COOLIFY_RS_SERVICE_LIMITS` | `off` | `on` enables sections 2 to 4 |
| `COOLIFY_RS_SERVICE_MEMORY_CAP` | `75` | Memory cap of one container, in percent of the server's memory |
| `COOLIFY_RS_SERVICE_PIDS_CAP` | `4096` | Process cap of one container |
| `COOLIFY_RS_SERVICE_CPU_CAP` | unset | CPU cap of one container, in percent of the server's CPUs; unset means no CPU cap |

An invalid value is a startup error that names the variable, not a silent default.

The settings are instance-wide. Per-server settings would need somewhere to keep them, and the upstream schema has
no column for them (ADR 0004); they are left for a later decision.

### 2. Default caps for containers that declare none

At each start of a service (`StartService`, and the deploy of one part), every container of the service gets a
cap for each dimension where it declares nothing:

| Dimension | Counts as declared when the container has any of | Cap written |
| --- | --- | --- |
| Memory | `mem_limit`, `memswap_limit`, `mem_reservation`, `deploy.resources.limits.memory`, `deploy.resources.reservations.memory` | `mem_limit`: the server's memory times `COOLIFY_RS_SERVICE_MEMORY_CAP`, rounded down to whole MiB |
| Processes | `pids_limit`, `deploy.resources.limits.pids` | `pids_limit: COOLIFY_RS_SERVICE_PIDS_CAP` |
| CPU (only when `COOLIFY_RS_SERVICE_CPU_CAP` is set) | `cpus`, `cpu_quota`, `cpu_period`, `cpu_count`, `cpu_percent`, `cpuset`, `deploy.resources.limits.cpus` | `cpus`: the server's CPUs times the percentage, at least 0.5, two decimals |

Rules:

- **The user's values always win.** A declared value is never changed, raised or removed. A value with a variable
  in it (`'${OPENWA_MEM_LIMIT:-2g}'`) counts as declared.
- **Where in the container.** A container with a `deploy.resources.limits` section gets its caps inside it
  (`memory`, `pids`, `cpus`). Docker Compose refuses a top-level `mem_limit`, `cpus` or `pids_limit` beside that
  section, even for a dimension the section leaves out ("can't set distinct values"). Without the section the caps
  are the top-level keys of the table; reservations or `replicas` alone do not count as the section.
- **A cap, not a quota.** The caps bound what one runaway container can take: 75% of a 4 GiB server is 3 GiB per
  container, enough for heavy stacks (Supabase, ClickHouse) and small enough that the host and the proxy survive.
  Caps do not add up to the server's size and are not meant to. Section 3 is about the sum.
- **No CPU cap by default.** CPU does not take the host down, and a CPU cap slows every container even when the
  server is idle. Fair sharing already holds while every container has the default `cpu_shares`.
- **Unknown server size.** Without `server_metadata.memory_bytes` (or `cpus`) there is no memory (or CPU) cap. The
  process cap still applies, and the start log says to refresh the server's details. coolify-rs does not gather the
  metadata on its own during a start.
- **Where.** The caps are applied in `save_compose_configs` (`crates/coolify-jobs/src/services/mod.rs`), the one
  place that writes a service's `docker-compose.yml` to its server. Every `docker compose` command of the service
  reads that file, so no command can start a container without them. The stored `docker_compose`, the API answers
  and the Compose editor keep upstream's bytes. The file is rewritten from the stored Compose file at every start,
  so turning the switch off takes the caps away at the next start.
- **Visible.** The start log has a line for each container that was capped, with the values. A capped container
  hits its own cgroup's OOM killer, restarts by its restart policy, and shows as restarting or degraded, as a
  container with a user-written limit does.
- Swarm destinations and the TCP proxies of public service databases are not changed.

### 3. Capacity warnings

At each start, coolify-rs adds up the memory the server's resources claim and prints the total in the start log, as a
warning when it is over 90% of the server's memory. It never refuses the start.

- **What counts:** every application, standalone database and service container on the server (applications
  through their destination and additional destinations) whose last known status is running, starting,
  restarting or degraded, plus the service being started.
- **How much each claims:** its memory reservation (`mem_reservation`, `deploy.resources.reservations.memory`,
  `limits_memory_reservation`) if it has one; otherwise its memory limit (`mem_limit`,
  `deploy.resources.limits.memory`, `limits_memory`) if it has one; otherwise 256 MiB. Hard limits and the
  section 2 caps are not summed, because limits are meant to overcommit.
- Values with variables are resolved from the service's environment variables, as Compose would resolve them
  from the `.env` file coolify-rs writes. A value that still cannot be read counts as 256 MiB, and the warning
  names it.
- CPU is reported in the same line (the sum of the declared CPU limits against the server's CPUs) but never
  warns, for the reason in section 2.

The 90% threshold and the 256 MiB floor are constants in this first version.

### 4. Architecture warnings

When a service from a template (`services.service_type` set) starts on a server whose `server_metadata.arch` does
not match the template's `amd_only` (`x86_64`, `amd64`) or `arm_only` (`aarch64`, `arm64`), the start log warns
that the images may not run there. An unknown architecture gives no warning. The start is never refused.

### 5. Code, tests and documents

- The transformation and the accounting are pure functions in a new module,
  `crates/coolify-jobs/src/services/limits.rs`: Compose file, server facts and settings in, Compose file and
  warning lines out. The start paths call them and send the warnings through `warning_commands`, quoted as
  today.
- Unit tests: each dimension capped and left alone, every key of the "declared" lists, variables, missing server
  facts, rounding, and the accounting rules.
- With the switch off, a test checks that the file written is the stored `docker_compose` byte for byte, and the
  `service_parser.rs` fixtures keep passing unchanged.
- An integration test starts a service through a recording stand-in for `ssh` and checks the file written and the
  start log, with the switch off (the stored bytes, no new lines) and on.
- A live SSH test writes the capped file to the SSH test host and reads it back. The test host's `docker` is a
  stand-in, so a second test runs `docker compose config` over capped files of every shape where the `docker` CLI
  is available. That Docker applies the caps (`HostConfig.Memory`, `PidsLimit`, `NanoCpus`) was checked by hand
  against a local Docker Engine when the feature was built.
- `docs/KNOWN_LIMITATIONS.md` describes the divergence when the switch is on; `docs/INSTALL.md` lists the
  variables; `docs/FEATURE_INVENTORY.md` and `docs/PROJECT_STATE.md` record the feature.

## Alternatives rejected

- **Writing the caps into the stored `docker_compose` or `docker_compose_raw`.** The API would answer with bytes
  upstream would not, the caps would mix with the user's own edits, and they would stay behind when the switch is
  turned off or the database goes back to Coolify.
- **A second Compose file (`-f docker-compose.coolify-rs.yml`).** Every `docker compose` command of a service
  would need the extra `-f`. A single command without it would quietly recreate containers without caps.
- **Limit columns or a table for services.** The schema is upstream's (ADR 0004).
- **Changing limits while containers run** (`docker update` driven by Sentinel's metrics). It needs Sentinel, it
  flaps, and lowering a limit under a running process kills it in the middle of its work.
- **Refusing a start when the server is full.** The totals are estimates (the 256 MiB floor, values that cannot be
  read, statuses that lag). A wrong refusal stops a deploy that would have worked. A refusal may come later as its
  own opt-in, once the warnings have proven accurate.
- **A plugin.** Plugins cannot read Compose files (they need `read:sensitive`, ADR 0011 §2), cannot run commands on
  servers (ADR 0011 §6), and have no hook in a service's start.
- **Caps on applications and standalone databases.** They have upstream's Resource Limits page, and their default
  of no limit is the user's choice there. They count in section 3, but are not capped.

## Consequences

- With the switch on, the containers of a service get their caps at the next start or redeploy. Docker Compose
  recreates the containers whose configuration changed. Restarting a single part (`docker restart`) keeps the
  settings the container was created with.
- A heavy stack on a small server can now be OOM-killed inside its own cgroup where it used to borrow from the
  host. This is the intended trade (one service restarts instead of the whole server failing), and the start log
  shows the cap that was applied. A user who needs more writes their own limit, which wins.
- The capacity warning is only as good as `server_metadata`: refreshing a server's details after resizing it is
  part of using the feature.
- The caps follow the server a service runs on: a service moved or cloned to another server gets caps computed
  for that server at its first start there, because the file is written at every start.
- Open questions for a later decision: per-server settings and where to keep them; Docker Compose applications
  (build pack `dockercompose`), which upstream's Resource Limits do not cover either; an opt-in refusal; lowering
  the OOM score of the Coolify proxy and Sentinel.
