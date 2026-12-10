# Zenyx Cloud 8 as a database host

The production runbook for a fresh, dedicated Zenyx Cloud 8 that coolify-rs 1.2.0 turns into a database host (ADR
0016, [DATABASE_HOSTS.md](../../docs/DATABASE_HOSTS.md)). The host runs a shared MySQL 8.4 and PostgreSQL 18, and a
Redis for each project that asks for one.

**Go-live rule.** No production data goes on a host before its section 4 passes. Before the first production host of
a coolify-rs release, section 6 also passes once on a Cloud 8 or an equivalent Ubuntu 24.04 KVM server. For 1.0.0,
1.0.1, 1.1.0 and 1.2.0, that check on a real server is still outstanding
([release notes](../../docs/releases/v1.0.0.md)). The agent lab (`compat/dbhost/lab`) covers the engines, backups and
restores, but it cannot check a real boot, the provider's firewall, SSH from your own network or recovery from your S3
service.

| | |
| --- | --- |
| Plan | Zenyx Cloud 8 |
| Hardware | 4 vCPU, 8 GB RAM (the kernel reports about 7923 MiB), 150 GB disk |
| System | Ubuntu 24.04 LTS on KVM |
| Expected sizing | [`profile.toml`](profile.toml) |
| Host check | [`verify-host.sh`](verify-host.sh) |

Placeholders: `db.example.com` is the database host's name, `<host-ip>` its address, `<coolify-ip>` the address of the
server coolify-rs runs on, `<admin-ip>` your own, and `<app-servers>` the addresses of the servers whose applications
use the databases.

## 1. Before you start

- **coolify-rs runs on another server,** with `COOLIFY_RS_DATABASE_HOSTS=on`. It is never installed on the database
  host, and the database host never runs Coolify resources or a proxy. A Cloud 8 of its own suits it: its Compose limits
  are set for that size ([coolify-rs sizing](../coolify-rs/README.md#sizing)). On the coolify-rs server, add the line to
  `/data/coolify/source/.env` and recreate the container
  ([Change a setting](../../docs/INSTALL.md#change-a-setting)), then check it:

  ```bash
  docker exec coolify printenv COOLIFY_RS_DATABASE_HOSTS
  ```

- **Order a new server.** A Cloud 8 with Ubuntu 24.04 LTS (KVM), hostname `db.example.com` in the order form. Never
  reuse a server that ran databases: the setup refuses one with `/data/managed-mysql`, `/data/managed-postgresql` or
  `/data/redis`.
- **SSH access as root, with keys only.**
  - Add the public key of the private key coolify-rs will use (Keys & Tokens in coolify-rs) to
    `/root/.ssh/authorized_keys`.
  - Add your own key too, so that you have a way in that does not depend on coolify-rs:

    ```bash
    ssh-copy-id root@<host-ip>
    ```

  The hardening turns password logins off only when root or a sudo user has an administrator key, so it does not
  lock you out. Test both keys in separate sessions, and make sure you can open the provider's console before the
  setup.
- **DNS.** An `A` record `db.example.com` pointing to `<host-ip>`. This is `PUBLIC_HOST`: applications on other
  servers connect to it, and it is in the servers' TLS certificates. Add an `AAAA` record only if the server has an IPv6
  address of its own. Make sure no wildcard, old `AAAA` or `CNAME` answers for the name:

  ```bash
  dig +short A db.example.com
  ```

  ```bash
  dig +short AAAA db.example.com
  ```

- **The provider's firewall,** if one is in front of the server. The host guards these ports itself as well.

  | Port | Open to |
  | --- | --- |
  | 22 (SSH) | `<coolify-ip>` and `<admin-ip>` |
  | 25060 (MySQL) | `<app-servers>` |
  | 25061 (PostgreSQL) | `<app-servers>` |
  | The port of each Redis a project opens to other servers (from 26379 up) | `<app-servers>` |
  | 80 and 443 | nobody: a database host serves no web traffic and runs no proxy |

- **S3 for backups.** Off-site backups are required in production. Prepare:
  - A bucket, for example in STRATO HiDrive's S3 (`https://s3.hidrive.strato.com`, the default endpoint), and an
    access key that can read and write only that bucket.
  - A folder (`BACKUP_S3_PREFIX`) for this host alone, for example `db.example.com`. Two hosts never share one: a
    backup run refuses a folder that holds another server's backups.
  - No lifecycle or expiry rule on that folder. The host removes its own old backups (49 days in S3 by default);
    a rule that deletes objects by age breaks the backups that still need them.

  The form takes the values typed in; it cannot yet copy them from one of the team's S3 storages.
- **An alert webhook** (Discord, Slack, Telegram or any URL that takes JSON). Production hosts need one: it is how
  you hear of a failed backup, a full disk or a stopped database.
- **A place for the backup key and the recovery values,** such as a team password manager entry. After the setup it
  holds the backup key and the S3 endpoint, region, bucket and folder; a recovery needs all of them.

## 2. Add the server to coolify-rs

1. **Servers → Add.** User `root`, port 22, the private key from section 1.
2. **Proxy:** set the proxy type to **None**. A database host never runs Traefik or Caddy.
3. **Validate Server.** coolify-rs pins the host key and installs Docker.
4. **Deploy nothing on it.** A server with resources cannot become a database host.

## 3. Make it a database host

**Database Hosts → New Database Host** (or, on the server, **Database Host → Make Database Host**), then:

1. **Server.** Pick the Cloud 8. If it is not offered, the list says why: resources, a running proxy, a user other than
   root, or a server that is unreachable.
2. **Check.** The agent is uploaded and the server check runs. Expected warnings until you fill them in: no alert
   webhook, and backups that are off.
3. **Configure.** The profile pre-selects the engines, the backup targets and the schedules. Fill in what belongs to
   this deployment:

   | Setting | Value |
   | --- | --- |
   | Public host | `db.example.com` |
   | MySQL | on, allowed addresses `<app-servers>` ("Allow Servers" picks the team's Coolify servers) |
   | PostgreSQL | on, version 18, allowed addresses `<app-servers>` |
   | Backups | **On This Server** and **In S3**; daily at 02:00 UTC; 7 days on this server |
   | S3 | the endpoint, region, bucket and keys from section 1; **S3 Folder** this host's own folder |
   | Maintenance window | Sunday 03:30 UTC |
   | Timezone | UTC |
   | SSH allowed CIDRs | `<coolify-ip>` (pre-filled and locked) and `<admin-ip>` |
   | Alerts | the webhook from section 1 |

   Leave "Advanced" alone unless you have a measured reason.
4. **Review.** Compare the RAM, CPU count and disk size the check reports with section 5. The sizing uses what the
   server reports, not what the plan advertises: a disk sold as 150 GB (decimal) is about 140 GiB, and the matching
   still recognises it as a Cloud 8, with smaller disk budgets. If the plan differs from section 5, check that its
   disk and memory budgets fit the workload before you go on.
5. **Set Up.** One task runs the six components (hardening, MySQL, PostgreSQL, Redis, backups, monitoring) and ends
   with a first backup. It takes several minutes; the log shows each step. You can close the sheet; the task
   continues on the server. If it fails, fix the cause it names and run **Set Up** again on the same server.
6. **Backup Key.** Copy the key into the place from section 1, with the S3 endpoint, region, bucket and folder.
   Without the key no backup can be read, not even by you:

   ```bash
   ssh root@db.example.com cat /etc/coolify-dbhost/backup.key
   ```

   Never store it in a repository, a ticket or a chat. Then press **I Have Saved It**.

## 4. Check the host

### The host check

Five minutes after **I Have Saved It**, when the health checks have run, run the host check from the repository root of
the coolify-rs release that manages the host:

```bash
ssh -o BatchMode=yes root@db.example.com 'bash -s' < deploy/zenyx-cloud-8/verify-host.sh
```

It changes nothing on the host and prints no secret. It checks the agent version against this release (pass another
version as `'bash -s -- 1.0.0'`), that the setup finished, the production settings (SSH allowlist, alert webhook,
backups in S3), Docker, ufw, the port guard, fail2ban, chrony, earlyoom and the automatic updates, the timers, the SSH
login methods, swap and the kernel settings, the engines' health, the backup key's owner, mode and confirmed copy, the
age of the newest complete backup, and that the health checks ran recently and report no open problem. It ends with
`READY` (exit 0) or `NOT READY` and the failed checks (exit 1).

Then reboot the host from your own SSH session, wait five minutes, and run the host check again:

```bash
ssh root@db.example.com reboot
```

- [ ] The host check says `READY` after the setup.
- [ ] The host check says `READY` after the reboot.

### From coolify-rs and the application servers

- [ ] **Overview** is healthy, with no open notice.
- [ ] **Capacity** matches the plan you reviewed at setup.
- [ ] **coolify-rs still connects** after the hardening and the reboot: **Validate Server** passes, and the Overview
      refreshes.
- [ ] **SSH.** From an address outside the SSH allowed CIDRs, `ssh root@db.example.com` does not connect. Check the
      SSH rules against the CIDRs you set:

  ```bash
  ssh root@db.example.com ufw status
  ```

- [ ] **Database ports.** From one of `<app-servers>`, each published engine port accepts a connection; from an address
      outside the allowed addresses, it does not. Repeat for each address family DNS publishes:

  ```bash
  nc -vz -w 5 db.example.com 25060
  ```

  ```bash
  nc -vz -w 5 db.example.com 25061
  ```

- [ ] **A test project.** Create `smoketest` with MySQL, PostgreSQL and Redis; run **Test** on each (every check
      passes, every denial is denied); connect from one of `<app-servers>` with the public connection values and TLS.
- [ ] **Backups.** **Back Up Now**, then **Check Backups**: both succeed, and the recovery timeline shows both
      repositories.
- [ ] **Restore.** Restore `smoketest`'s PostgreSQL database to a point in time **into a copy**; then delete the copy.
- [ ] **Alert.** **Send Test Alert** arrives at the webhook.
- [ ] **Health checks and alerts.** Stop the project's Redis (`docker stop redis-smoketest`): within ten minutes the
      webhook gets the alert, and after `docker start redis-smoketest` the recovery message.
- [ ] **Lockout guard.** Change the SSH allowed CIDRs in Settings (add `<admin-ip>` again, for example). While the task
      runs, `systemctl list-timers coolify-dbhost-lockout.timer` shows the guard's timer; once it has ended, the timer is
      gone and the Overview has no "A change was undone" notice.
- [ ] **Clean up.** Delete `smoketest` (its safety copy stays for the configured days), and run the host check once
      more.

### Go-live record

Keep a record with the host's entry in the password manager, never in this repository: the date, the coolify-rs
version, the host check's last line, who ran the checks, and where the backup key and the S3 values are kept.

## 5. Expected numbers

These values are for the reference measurements: 7923 MiB RAM, 4 vCPU and a 150 GiB root filesystem, every sizing
setting on auto. [`profile.toml`](profile.toml) has the full set, which the sizing tests check.

| Memory | MiB |
| --- | ---: |
| System, Docker, SSH and health checks | 600 |
| MySQL (buffer pool 1920) | 2270 |
| PostgreSQL (`shared_buffers` 1188) | 1738 |
| File cache | 792 |
| **Left for Redis** | **2523** (9 Redis at 256 MiB) |

| Disk | GiB, backups also on the server | GiB, backups in S3 only |
| --- | ---: | ---: |
| System, images and swap | 12 | 12 |
| Kept free (20%) | 30 | 30 |
| Backups on this server | 36 | 0 |
| **Data, WAL and binary logs** | **72** | **108** |

| Engine | Value |
| --- | --- |
| MySQL `max_connections` | 108 |
| PostgreSQL `max_connections` | 175 |
| Redis default memory limit | 256 MiB |
| Swap | 1980 MiB |

## 6. Recovery and removal

These need a second, disposable server of the same size, and S3 backups. Run them before the first production host
of a release, never on a production host.

- [ ] **Recover from S3.** On the source host, write a known value in each durable engine of a test project. Run
      **Back Up Now**, then **Copy to S3 Now**, and note the backup's run. Shut the source host down, so that nothing
      writes to its S3 folder any more. Add a fresh server to coolify-rs as in section 2, then **Database Hosts →
      Recover Database Host**: the source host's S3 values and backup key, **Find Backups**, the noted run, **Recover
      Database Host**. The task ends with "the database host is recovered". Point the test host name at the new
      server, then check that the project list is the same, that **Test** passes on each engine, and that the known
      values read back from an allowed application server over TLS. Run the host check of section 4 on the new host.
- [ ] **Update Agent.** After an upgrade of coolify-rs that ships a new agent, the Overview says "Agent outdated" and
      offers **Update Agent**; afterwards the host is ready again, and the host check passes with the new version.
- [ ] **Removal.** On the recovered host, **Settings → Remove Database Host**, with the timers stopped. Afterwards
      coolify-rs lists it as an ordinary server, and an application still connects with the old connection values.
