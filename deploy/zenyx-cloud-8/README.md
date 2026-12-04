# Zenyx Cloud 8 as a database host

The runbook for the reference server of the database hosts feature (ADR 0016): one Zenyx Cloud 8 that coolify-rs turns
into a database host for MySQL, PostgreSQL and Redis.

**Status: the release checklist.** The screens and commands below are the ones coolify-rs has. Sections 4 and 6 are
the checks that the agent lab (`compat/dbhost/lab`) cannot make, because it stubs systemd, ufw and journald: they are
run on a real Cloud 8, or a KVM VM of the same size, before a release.

| | |
| --- | --- |
| Plan | Zenyx Cloud 8 |
| Hardware | 4 vCPU, 8 GB RAM (the kernel reports about 7923 MB), 150 GB disk |
| System | Ubuntu 24.04 LTS on KVM |
| Expected sizing | [`profile.toml`](profile.toml) |

Placeholders: `db.example.com` is the database host's name, `<host-ip>` its address, `<coolify-ip>` the address of the
server coolify-rs runs on, `<admin-ip>` your own, and `<app-servers>` the addresses of the servers whose applications
use the databases.

## 1. Before you start

- **coolify-rs runs on another server,** with `COOLIFY_RS_DATABASE_HOSTS=on`. It is never installed on the database
  host, and the database host never runs Coolify resources or a proxy. On the coolify-rs server, add the line to
  `/data/coolify/source/.env` and recreate the container
  ([Change a setting](../../docs/INSTALL.md#change-a-setting)), then check it:

  ```bash
  docker exec coolify printenv COOLIFY_RS_DATABASE_HOSTS
  ```
- **Order the server.** A Cloud 8 with Ubuntu 24.04 LTS (KVM). Hostname in the order form: `db.example.com`.
- **SSH access as root, with keys only.**
  - Add the public key of the private key coolify-rs will use (Keys & Tokens in coolify-rs) to
    `/root/.ssh/authorized_keys`.
  - Add your own key too, so that you have a path in an emergency:

    ```bash
    ssh-copy-id root@<host-ip>
    ```

  The hardening step turns password logins off only when an administrator key exists, so it never locks you out.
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
  | 26379 and up (Redis, one port per project that opens one) | `<app-servers>` |
  | 80 and 443 | nobody: there is no console and no proxy on a database host |

- **S3 for backups.** A bucket and an access key, for example in STRATO HiDrive's S3 (`https://s3.hidrive.strato.com`,
  the default endpoint). The values are typed into the form; it cannot yet copy them from one of the team's S3
  storages.
- **An alert webhook** (Discord, Slack, Telegram or any URL that takes JSON), if you want alerts. It can be added later.

## 2. Add the server to coolify-rs

1. **Servers → Add.** User `root`, port 22, the private key from step 1.
2. **Proxy:** set the proxy type to **None**. A database host never runs Traefik or Caddy.
3. **Validate Server.** coolify-rs pins the host key and installs Docker.
4. **Deploy nothing on it.** A server with resources cannot become a database host.

## 3. Make it a database host

**Database Hosts → New Database Host** (or, on the server, **Database Host → Make Database Host**), then:

1. **Server.** Pick the Cloud 8. If it is not offered, the list says why: resources, a running proxy, a user other than
   root, or a server that is unreachable.
2. **Check.** The agent is uploaded and the preflight runs. Expected warnings until you fill them in: no alert webhook,
   and backups that are off.
3. **Configure.** On a Cloud 8 these are pre-selected (`profile.toml`, `[recommended]`):

   | Setting | Value |
   | --- | --- |
   | Public host | `db.example.com` |
   | MySQL | on, allowed addresses `<app-servers>` ("Allow Servers" picks the team's Coolify servers) |
   | PostgreSQL | on, version 18, allowed addresses `<app-servers>` |
   | Backups | on this server **and** in S3; daily at 02:00 UTC; 7 days on this server |
   | Maintenance window | Sunday 03:30 UTC |
   | Timezone | UTC |
   | SSH allowed CIDRs | `<coolify-ip>` (pre-filled and locked) and `<admin-ip>` |
   | Alerts | the webhook, if you have one |

   Leave "Advanced" alone unless you have a measured reason.
4. **Review.** The capacity plan beside the form must show the numbers of section 5. If it does not, the server is not
   the expected model: stop and compare `profile.toml` with what preflight reported.
5. **Set Up.** One task runs the six components (hardening, MySQL, PostgreSQL, Redis, backups, monitoring). It takes
   several minutes; the log shows each step. You can close the sheet; the task continues on the server.
6. **Backup Key.** Copy the key to a password manager now. Without it, no backup can be read, not even by you:

   ```bash
   ssh root@db.example.com cat /etc/coolify-dbhost/backup.key
   ```

   Never store it in a repository or a chat. Then press "I Have Saved It".

## 4. Check the result

Each check below is part of the release checklist on the reference server.

- [ ] **Overview** is healthy, with no open notice except the ones you expect.
- [ ] **Capacity** matches section 5.
- [ ] **coolify-rs still connects** after the hardening: "Validate Server" passes, and the Overview refreshes.
- [ ] **Port guard at boot.** Reboot the server from your own SSH session, then check that the guard is the first rule,
      and that a database port is refused from an address that is not allowed:

  ```bash
  ssh root@db.example.com reboot
  ```

  ```bash
  ssh root@db.example.com iptables -S DOCKER-USER
  ```

  ```bash
  nc -vz -w 5 db.example.com 25060
  ```

  The first command after the reboot must show `-A DOCKER-USER -j DB-GUARD` first. `nc`, run from an address that is
  not allowed, must time out.
- [ ] **Timers** are active:

  ```bash
  ssh root@db.example.com systemctl list-timers 'coolify-dbhost-*'
  ```

- [ ] **A test project.** Create `smoketest` with MySQL, PostgreSQL and Redis; run **Test** on each (every check
      passes, every denial is denied); connect from one of `<app-servers>` with the public connection values.
- [ ] **Backups.** "Back Up Now", then "Check Backups": both succeed, and the recovery timeline shows both
      repositories.
- [ ] **Restore.** Restore `smoketest`'s PostgreSQL database to a point in time **into a copy**; then delete the copy.
- [ ] **Alert.** "Send Test Alert" arrives at the webhook.
- [ ] **The parts the lab stubs.**

  ```bash
  ssh root@db.example.com 'ufw status verbose; sshd -T | grep -E "^(permitrootlogin|passwordauthentication) "'
  ```

  ```bash
  ssh root@db.example.com 'fail2ban-client status sshd; swapon --show; sysctl vm.swappiness vm.overcommit_memory'
  ```

  ufw is active, denies incoming by default and allows SSH only from the allowed CIDRs; sshd answers
  `permitrootlogin without-password` and `passwordauthentication no`; the `sshd` jail runs; the swap is about 1980 MB;
  `vm.swappiness = 1` and `vm.overcommit_memory = 1`.
- [ ] **Lockout guard.** Change the SSH allowed CIDRs in Settings (add `<admin-ip>` again, for example). While the task
      runs, `systemctl list-timers coolify-dbhost-lockout.timer` shows the guard's timer; once it has ended, the timer is
      gone and the Overview has no "A change was undone" notice.
- [ ] **Restart needed.** After an unattended upgrade that needs one, the Overview says "Restart needed"; after the
      reboot, the notice is gone.
- [ ] **Health checks and alerts.** Stop a project's Redis (`docker stop redis-smoketest`): within ten
      minutes the webhook gets the alert, and after `docker start redis-smoketest` the recovery message.
- [ ] **Clean up.** Delete `smoketest` (its safety copy stays for the configured days).

## 5. Expected numbers

Generated from database-deployer at `a917bde` for this machine; the full set is in [`profile.toml`](profile.toml).

| Memory | MB |
| --- | ---: |
| System, Docker, SSH and health checks | 600 |
| MySQL (buffer pool 1920) | 2270 |
| PostgreSQL (`shared_buffers` 1188) | 1738 |
| File cache | 792 |
| **Left for Redis** | **2523** (9 Redis at 256 MB) |

| Disk | GB, backups also on the server | GB, backups in S3 only |
| --- | ---: | ---: |
| System, images and swap | 12 | 12 |
| Kept free (20%) | 30 | 30 |
| Backups on this server | 36 | 0 |
| **Data, WAL and binary logs** | **72** | **108** |

| Engine | Value |
| --- | --- |
| MySQL `max_connections` | 108 |
| PostgreSQL `max_connections` | 175 |
| Redis default memory limit | 256 MB |
| Swap | 1980 MB |

## 6. Recovery and removal

These need a second server of the same size, and S3 backups.

- [ ] **Recover from S3.** Make the first host's newest backup reach S3 ("Copy to S3 Now"). Order a fresh Cloud 8,
      add it to coolify-rs (section 2), then **Database Hosts → Recover Database Host**: the S3 values, the backup key,
      **Find Backups**, the newest backup, **Recover Database Host**. The task ends with "the database host is recovered", the new
      host's Databases list the same projects, and **Test** passes on each.
- [ ] **Update Agent.** After an upgrade of coolify-rs that ships a new agent, the Overview says "Agent outdated" and
      offers **Update Agent**; afterwards the host is ready again.
- [ ] **Removal.** On the recovered host, **Settings → Remove Database Host**, with the timers stopped. Afterwards
      coolify-rs lists it as an ordinary server, and an application still connects with the old connection values.

## 7. Moving from a database-deployer server

A server that database-deployer set up is not taken over (ADR 0016). Its data moves project by project: export each
project on the old server, create the project on this host, and import the file with "Import…". The old server keeps
running until the last project has moved. The order and the downtime are in
[Moving data from a database-deployer server](../../docs/DATABASE_HOSTS.md#moving-data-from-a-database-deployer-server).
