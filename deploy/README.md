# deploy/

How coolify-rs is deployed, and the servers it is measured on. Each folder ends in the checklist that is run before a
release.

| Folder | What |
| --- | --- |
| [`coolify-rs/`](coolify-rs/) | coolify-rs itself: the container image and the Docker Compose install, and their release checks. |
| [`zenyx-cloud-8/`](zenyx-cloud-8/) | Zenyx Cloud 8 as a database host: 4 vCPU, 8 GB RAM, 150 GB disk, Ubuntu 24.04 LTS on KVM. The reference server. |

## Database host reference servers

A database host folder (ADR 0016, `docs/DATABASE_HOSTS.md`) describes one server model: what it is, how to set it up
from the UI, and the numbers it must produce. The sizing tests (`crates/coolify-dbhost/tests/profiles.rs`) read every
`deploy/*/profile.toml`; a folder without one, such as `coolify-rs/`, is not a server profile.

| File | Contents |
| --- | --- |
| `README.md` | The runbook: ordering the server, DNS, the provider's firewall, adding it to coolify-rs, making it a database host, the settings to choose, and the checks afterwards. |
| `profile.toml` | The machine's facts, the recommended choices, and the expected sizing. `crates/coolify-dbhost/tests/profiles.rs` compares the Rust capacity plan and renderers with it. |

## Rules

- **No secrets, host names or addresses.** Runbooks and profiles describe a setup or a server model, not a deployment.
  Use placeholders such as `db.example.com` and the documentation ranges `192.0.2.0/24`, `198.51.100.0/24`,
  `203.0.113.0/24` and `2001:db8::/32`.
- **Expected values are generated, never edited by hand.** They come from database-deployer's own generators at the
  revision named in the profile, run with the machine's RAM, CPU count and disk. Change them only by running the
  generators again at a new revision, and say so in the commit.
- **Recommended choices are decisions,** not generated values. They are marked as such in `profile.toml`.
- **Another server model gets its own folder,** named `<provider>-<plan>` in lower case, with the same two files.
- **A change to the image or the Compose files** updates `coolify-rs/README.md` and `docs/INSTALL.md` in the same commit.
