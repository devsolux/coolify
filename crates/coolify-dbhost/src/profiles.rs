//! The reference servers of `deploy/`: the hardware each profile describes, and the settings "Make Database Host"
//! pre-selects on a matching server. `tests/profiles.rs` checks these against each `profile.toml`.

use serde::Serialize;

use crate::config::{HostFacts, Module};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Profile {
    /// The folder in `deploy/`.
    pub id: &'static str,
    pub name: &'static str,
    pub ram_mb: i64,
    pub cpus: i64,
    pub disk_gb: i64,
    /// `[recommended]`, as settings.
    pub recommended: &'static [(&'static str, &'static str)],
}

pub const PROFILES: &[Profile] = &[Profile {
    id: "zenyx-cloud-8",
    name: "Zenyx Cloud 8",
    ram_mb: 7923,
    cpus: 4,
    disk_gb: 150,
    recommended: &[
        ("MANAGED_MYSQL_ENABLED", "true"),
        ("MANAGED_POSTGRES_ENABLED", "true"),
        ("POSTGRES_VERSION", "18"),
        ("BACKUP_LOCAL_ENABLED", "true"),
        ("BACKUP_S3_ENABLED", "true"),
        ("BACKUP_ONCALENDAR", "*-*-* 02:00:00 UTC"),
        ("MAINTENANCE_ONCALENDAR", "Sun *-*-* 03:30:00 UTC"),
        ("SERVER_TIMEZONE", "UTC"),
    ],
}];

/// The profile of a server with these facts: the same CPUs, and memory and disk within a few percent, as
/// providers' images differ slightly in what the kernel reports.
pub fn matching(facts: &HostFacts) -> Option<&'static Profile> {
    let near = |have: i64, want: i64, percent: u64| {
        have.abs_diff(want) <= want.unsigned_abs() * percent / 100
    };
    PROFILES.iter().find(|p| {
        // df -BG reports GiB. Providers may sell the same nominal disk size in decimal GB.
        let decimal_disk_gib = ((p.disk_gb * 1_000_000_000) + (1 << 30) - 1) / (1 << 30);
        facts.cpus == p.cpus
            && near(facts.ram_mb, p.ram_mb, 3)
            && (near(facts.disk_gb, p.disk_gb, 5) || near(facts.disk_gb, decimal_disk_gib, 5))
    })
}

/// The component a recommendation belongs to, when it needs one.
fn component(key: &str) -> Option<Module> {
    if key.starts_with("MANAGED_MYSQL") {
        Some(Module::Mysql)
    } else if key.starts_with("MANAGED_POSTGRES") || key.starts_with("POSTGRES_") {
        Some(Module::Postgresql)
    } else if key.starts_with("BACKUP_") {
        Some(Module::Backups)
    } else {
        None
    }
}

/// The settings "Make Database Host" starts from: the profile's recommendations for what the agent can set up, and
/// each engine it cannot set up switched off (both are on by default).
pub fn starting_values(
    profile: Option<&Profile>,
    available: &[Module],
) -> Vec<(&'static str, &'static str)> {
    let mut out: Vec<(&'static str, &'static str)> = profile
        .map_or(&[][..], |p| p.recommended)
        .iter()
        .filter(|(k, _)| component(k).is_none_or(|m| available.contains(&m)))
        .copied()
        .collect();
    for (key, m) in [
        ("MANAGED_MYSQL_ENABLED", Module::Mysql),
        ("MANAGED_POSTGRES_ENABLED", Module::Postgresql),
    ] {
        if !available.contains(&m) {
            out.retain(|(k, _)| *k != key);
            out.push((key, "false"));
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_cloud_8_matches_and_other_servers_do_not() {
        let cloud8 = HostFacts {
            ram_mb: 7923,
            cpus: 4,
            disk_gb: 150,
        };
        assert_eq!(matching(&cloud8).unwrap().id, "zenyx-cloud-8");
        assert!(
            matching(&HostFacts {
                ram_mb: 7850,
                disk_gb: 152,
                ..cloud8
            })
            .is_some()
        );
        assert_eq!(
            matching(&HostFacts {
                disk_gb: 138,
                ..cloud8
            })
            .unwrap()
            .id,
            "zenyx-cloud-8"
        );
        assert!(
            matching(&HostFacts {
                disk_gb: i64::MIN,
                ..cloud8
            })
            .is_none()
        );
        assert!(matching(&HostFacts { cpus: 2, ..cloud8 }).is_none());
        assert!(
            matching(&HostFacts {
                ram_mb: 16000,
                ..cloud8
            })
            .is_none()
        );
        assert!(
            matching(&HostFacts {
                disk_gb: 80,
                ..cloud8
            })
            .is_none()
        );
        for p in PROFILES {
            for (k, v) in p.recommended {
                assert!(crate::config::find(k).is_some(), "{k}");
                assert!(crate::config::safe_text(v));
            }
        }
    }

    #[test]
    fn starting_values_leave_out_what_the_agent_cannot_set_up() {
        let p = PROFILES.first();
        let all = Module::ALL;
        assert_eq!(starting_values(p, &all), p.unwrap().recommended.to_vec());
        let v = starting_values(p, &[Module::Preflight, Module::Harden]);
        assert_eq!(
            v,
            [
                ("MAINTENANCE_ONCALENDAR", "Sun *-*-* 03:30:00 UTC"),
                ("SERVER_TIMEZONE", "UTC"),
                ("MANAGED_MYSQL_ENABLED", "false"),
                ("MANAGED_POSTGRES_ENABLED", "false"),
            ]
        );
        assert_eq!(
            starting_values(None, &[Module::Mysql]),
            [("MANAGED_POSTGRES_ENABLED", "false")]
        );
    }
}
