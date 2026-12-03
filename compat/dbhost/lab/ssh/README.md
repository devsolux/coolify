# The SSH lab of database hosts

An Ubuntu 24.04 server in a container that coolify-rs reaches over SSH as root and sets up as a database host from
scratch, as it would a real one. `crates/coolify-api/tests/database_hosts_ssh.rs` drives coolify-rs against it through
the web UI's endpoints:

1. it adds and validates the server;
2. it checks and enrolls it with MySQL, PostgreSQL and backups on the server;
3. it creates a project with every engine and tests its databases;
4. it backs up, restores a MySQL database to a point in time and from the backup, exports and imports;
5. it changes a setting and updates the agent;
6. it is restarted in the middle of a PostgreSQL point-in-time restore. The new coolify-rs must follow the task to
   its end.

```bash
make dbhost-agent                  # or scripts/dbhost-agent.sh: the agents coolify-rs installs
scripts/dbhost-lab-up.sh           # a fresh server on 127.0.0.1:2224; --down removes it
COOLIFY_RS_TEST_DBHOST=1 cargo test -p coolify-api --test database_hosts_ssh -- --nocapture
```

`scripts/test.sh` starts the lab and runs the test only when `COOLIFY_RS_TEST_DBHOST=1` is set. Without it the test
returns at once and passes, so a green run has not exercised the lab. A run takes minutes, because the server pulls
the engines' images.

## What is real and what is not

These parts are real:

- SSH: root logs in with a key, and coolify-rs pins the host key on its first connection.
- The agent, its upload and the checksum.
- Ubuntu's packages, Docker Engine (inside the container), and the engines' containers with their data.
- Backups, restores, the WAL archive, the firewall's iptables rules and the TLS certificates.

The container is privileged, with its own cgroup namespace, so Docker runs inside it. Docker's data is a volume of
its own, removed with the container.

No systemd runs in a container. PID 1 is a script named `systemd`, because the agent's preflight reads `/proc/1/comm`.
`bin/` holds stand-ins for the programs that need systemd or would change the Docker VM's kernel:

| Program | In the lab |
| --- | --- |
| `systemctl` | Restarting `docker` restarts dockerd, and `ssh` reloads sshd. Any other unit with a unit file runs its `ExecStart=`: `Type=oneshot` in the foreground, others in the background. `stop` ends what `systemd-run` started, and `is-active` checks it. |
| `systemd-run` | Starts the command in the background with `setsid`, after `--on-active=` seconds when given, and records its pid for `systemctl`. The agent's jobs and the lockout guard run through it. |
| `systemd-detect-virt` | Says `kvm`. |
| `sysctl`, `modprobe`, `swapon` | Reads are real; writes succeed and change nothing, so the Docker VM's kernel stays as it is. |
| `ufw`, `fail2ban-client`, `journalctl`, `timedatectl`, `chronyc` | Succeed with the answers the agent expects. |

The hardening's packages are installed in the image, so the hardening finds them. Everything else the setup does, it
does.

What only a real server checks:

- the boot-time port guard;
- ufw, fail2ban, swap, the kernel settings, the timers firing on their own, and reboots.

`deploy/zenyx-cloud-8/README.md` covers those.

The key in `../secrets/` is generated on the first run. It is a throwaway that never leaves this machine, and git
ignores it. `host_key.pub` beside it is the server's host key, which the test checks coolify-rs pinned.
