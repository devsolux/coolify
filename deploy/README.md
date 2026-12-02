# deploy/

Reference servers for database hosts (ADR 0016, `docs/DATABASE_HOSTS.md`). Each folder describes one server model that
coolify-rs is measured on: what it is, how to set it up from the UI, and the numbers it must produce.

**Status: planned.** The database hosts feature is not implemented yet. These files are written ahead of it, so that the
sizing tests (`crates/coolify-dbhost/tests/profiles.rs`) and the release checklist in each runbook have a fixed target.

| Folder | Server |
| --- | --- |
| [`zenyx-cloud-8/`](zenyx-cloud-8/) | Zenyx Cloud 8: 4 vCPU, 8 GB RAM, 150 GB disk, Ubuntu 24.04 LTS on KVM. The reference server. |

## What a profile holds

| File | Contents |
| --- | --- |
| `README.md` | The runbook: ordering the server, DNS, the provider's firewall, adding it to coolify-rs, making it a database host, the settings to choose, and the checks afterwards. |
| `profile.toml` | The machine's facts, the recommended choices, and the expected sizing. `crates/coolify-dbhost/tests/profiles.rs` will read every `deploy/*/profile.toml` and compare the Rust capacity plan and renderers with it. |

## Rules

- **No secrets, host names or addresses.** Profiles describe a server model, not a deployment. Use placeholders such as
  `db.example.com` and the documentation ranges `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24` and `2001:db8::/32`.
- **Expected values are generated, never edited by hand.** They come from database-deployer's own generators at the
  revision named in the profile, run with the machine's RAM, CPU count and disk. Change them only by running the
  generators again at a new revision, and say so in the commit.
- **Recommended choices are decisions,** not generated values. They are marked as such in `profile.toml`.
- **Another model gets its own folder,** named `<provider>-<plan>` in lower case, with the same two files.
