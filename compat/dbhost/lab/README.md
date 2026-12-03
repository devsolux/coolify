# The agent lab

`lab.sh` runs the agent (`coolify-dbhost`) against real Docker and a real MySQL 8.4 inside a Docker-in-Docker
container. Its scenarios are database-deployer's `tests/integration/lab.sh`, with the agent's names
(`../name-map.toml`).

```bash
make dbhost-agent
compat/dbhost/lab/lab.sh           # --keep leaves the container running
```

`scripts/test.sh` runs it only when `COOLIFY_RS_TEST_DBHOST=1` is set. A green run without it has not run the lab.

- `contract.sh` is database-deployer's `examples/xsolux/contract.sh` at `a917bde`, unchanged: every statement a
  tenant application runs against the managed MySQL. It needs only the names the agent keeps.
- `systemd-run` is a stub that starts the job in the background with `setsid`, so a job requested through
  `coolify-dbhost rpc` runs as it would under systemd.
- `systemctl`, `ufw` and `journalctl` are stubs in the lab. The port guard at boot, ufw, sshd and the lockout guard,
  fail2ban, swap, sysctl, timers and reboots are checked on a real server (`deploy/zenyx-cloud-8/README.md`).
