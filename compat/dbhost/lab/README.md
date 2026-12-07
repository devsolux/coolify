# The agent lab

`lab.sh` runs the agent (`coolify-dbhost`) against real Docker, MySQL 8.4, PostgreSQL 18 and Redis 8 inside a
Docker-in-Docker container: setup, projects, backups, restores, recovery onto a second host, jobs started through
`rpc`, health checks and alerts, and the maintenance window.

```bash
make dbhost-agent
compat/dbhost/lab/lab.sh           # --keep leaves the container running
```

`scripts/test.sh` runs it only when `COOLIFY_RS_TEST_DBHOST=1` is set. A green run without it has not run the lab.

- `contract.sh` is the tenant contract: every statement a tenant application runs against the managed MySQL, with a
  throwaway tenant that it removes again. A change of the agent that would break a tenant application fails here first.
- `systemd-run` is a stub that starts the job in the background with `setsid`, so a job requested through
  `coolify-dbhost rpc` runs as it would under systemd.
- `systemctl`, `ufw` and `journalctl` are stubs in the lab. The port guard at boot, ufw, sshd and the lockout guard,
  fail2ban, swap, sysctl, timers and reboots are checked on a real server (`deploy/zenyx-cloud-8/README.md`).
