# deploy/

How coolify-rs is deployed, and the servers it is measured on. Each folder ends in the checklist that is run before a
release.

| Folder | What |
| --- | --- |
| [`coolify-rs/`](coolify-rs/) | coolify-rs itself: the container image and the Docker Compose install, and their release checks. |
| [`zenyx-cloud-8/`](zenyx-cloud-8/) | Zenyx Cloud 8 as a database host: 4 vCPU, 8 GB RAM, 150 GB disk, Ubuntu 24.04 LTS on KVM. The reference server, and the size coolify-rs's own Compose limits are set for. |

## Database host reference servers

A database host folder (ADR 0016, `docs/DATABASE_HOSTS.md`) describes one server model: what it is, how to set it up
from the UI, and the numbers it must produce. The sizing tests (`crates/coolify-dbhost/tests/profiles.rs`) read every
`deploy/*/profile.toml`; a folder without one, such as `coolify-rs/`, is not a server profile.

| File | Contents |
| --- | --- |
| `README.md` | The runbook: ordering the server, DNS, the provider's firewall, adding it to coolify-rs, making it a database host, the settings to choose, and the checks afterwards. |
| `profile.toml` | The machine's facts, the recommended choices, and the expected sizing. `crates/coolify-dbhost/tests/profiles.rs` compares the Rust capacity plan and renderers with it. |
| `verify-host.sh` | The host check the runbook runs over SSH before production data goes on a host. Read-only; prints no secret. `apps/coolify-dbhost/tests/deploy.rs` checks its paths, units, containers and version against the agent. |

## Rules

- **No secrets, host names or addresses.** Runbooks and profiles describe a setup or a server model, not a deployment.
  Use placeholders such as `db.example.com` and the documentation ranges `192.0.2.0/24`, `198.51.100.0/24`,
  `203.0.113.0/24` and `2001:db8::/32`.
- **Expected values are what the agent gives the machine,** never tuned by hand. They are the capacity plan and the
  rendered configuration for the machine's RAM, CPU count and disk, and `crates/coolify-dbhost/tests/profiles.rs` holds
  the code to them. Change them only in the commit that changes the sizing, and say why in it.
- **Recommended choices are decisions,** not generated values. They are marked as such in `profile.toml`.
- **Another server model gets its own folder,** named `<provider>-<plan>` in lower case, with its own `README.md` and
  `profile.toml`. The host check reads the host's own settings, so its runbook runs `zenyx-cloud-8/verify-host.sh`
  instead of a copy.
- **A change to the image or the Compose files** updates `coolify-rs/README.md` and `docs/INSTALL.md` in the same commit.
