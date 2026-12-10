//! How the settings appear in coolify-rs's forms: groups, labels, help and the kind of control. Presentation only;
//! the rules are in [`crate::config`] and [`crate::settings`], and the agent checks every value again.
//!
//! The words follow coolify-rs's glossary: "Allowed addresses" for trusted sources, "Port guard" for the firewall chain,
//! "Health checks" for the watchdog.

use serde::Serialize;

use crate::config::{self, KEYS, Key, Module, Placement};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Access,
    Engines,
    Backups,
    Alerts,
    Host,
    /// Everything else, collapsed.
    Advanced,
}

impl Group {
    pub const ALL: [Group; 6] = [
        Group::Access,
        Group::Engines,
        Group::Backups,
        Group::Alerts,
        Group::Host,
        Group::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Group::Access => "Access",
            Group::Engines => "Engines",
            Group::Backups => "Backups",
            Group::Alerts => "Alerts",
            Group::Host => "Host",
            Group::Advanced => "Advanced",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Group::Access => "How applications on other servers reach the databases.",
            Group::Engines => "The database engines this host runs. Redis is always available.",
            Group::Backups => "Where backups are kept and for how long.",
            Group::Alerts => "Where the health checks send their alerts.",
            Group::Host => "The server itself: its clock, SSH access and swap.",
            Group::Advanced => "Rarely changed. The defaults suit most servers.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Text,
    /// `true` or `false`.
    Toggle,
    /// A number, or `auto` where the default is `auto`.
    Number,
    /// Addresses and networks, separated by spaces.
    Addresses,
    /// One of `options`.
    Choice,
    /// Never shown; sent apart from the other settings.
    Secret,
}

/// One setting in a form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Field {
    pub key: &'static str,
    pub group: Group,
    pub label: &'static str,
    pub help: &'static str,
    pub control: Control,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub options: &'static [&'static str],
    pub default: &'static str,
    /// The settings page may change it after setup.
    pub editable: bool,
    /// The setup component a toggle turns on: the form says when this agent cannot set it up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component: Option<Module>,
    /// Addresses that may reach a database engine: the form offers the team's servers for it.
    pub offers_servers: bool,
}

struct Shown {
    key: &'static str,
    group: Group,
    label: &'static str,
    help: &'static str,
    control: Control,
    options: &'static [&'static str],
}

const fn f(
    key: &'static str,
    group: Group,
    label: &'static str,
    help: &'static str,
    control: Control,
) -> Shown {
    Shown {
        key,
        group,
        label,
        help,
        control,
        options: &[],
    }
}

use Control::{Addresses, Choice, Number, Secret, Text, Toggle};
use Group::{Access, Advanced, Alerts, Backups, Engines, Host};

const SHOWN: &[Shown] = &[
    f(
        "PUBLIC_HOST",
        Access,
        "Public Host Name",
        "The name applications connect to, for example db.example.com. Clients check it against the server's certificate.",
        Text,
    ),
    f(
        "MYSQL_TRUSTED_SOURCES",
        Access,
        "MySQL Allowed Addresses",
        "Addresses and networks that may reach MySQL, separated by spaces. Empty means nobody from outside.",
        Addresses,
    ),
    f(
        "POSTGRES_TRUSTED_SOURCES",
        Access,
        "PostgreSQL Allowed Addresses",
        "Addresses and networks that may reach PostgreSQL, separated by spaces. Empty means nobody from outside.",
        Addresses,
    ),
    f(
        "SHARED_MEMORY_PERCENT",
        Engines,
        "Memory for Databases (%)",
        "The share of this server's memory that MySQL, PostgreSQL and Redis are sized for. The rest stays with Coolify and its applications.",
        Number,
    ),
    f(
        "MANAGED_MYSQL_ENABLED",
        Engines,
        "MySQL",
        "Runs MySQL 8.4 for the projects on this host.",
        Toggle,
    ),
    f(
        "MANAGED_POSTGRES_ENABLED",
        Engines,
        "PostgreSQL",
        "Runs PostgreSQL for the projects on this host.",
        Toggle,
    ),
    Shown {
        options: &["16", "17", "18"],
        ..f(
            "POSTGRES_VERSION",
            Engines,
            "PostgreSQL Version",
            "The major version. It is fixed after setup.",
            Choice,
        )
    },
    f(
        "BACKUP_LOCAL_ENABLED",
        Backups,
        "On This Server",
        "Keeps backups on this server's disk. They do not survive the loss of the server.",
        Toggle,
    ),
    f(
        "BACKUP_S3_ENABLED",
        Backups,
        "In S3",
        "Keeps backups in an S3 bucket, away from this server.",
        Toggle,
    ),
    f(
        "BACKUP_S3_ENDPOINT",
        Backups,
        "S3 Endpoint",
        "The address of the S3 service.",
        Text,
    ),
    f("BACKUP_S3_REGION", Backups, "S3 Region", "", Text),
    f("BACKUP_S3_BUCKET", Backups, "S3 Bucket", "", Text),
    f(
        "BACKUP_S3_PREFIX",
        Backups,
        "S3 Folder",
        "The folder in the bucket for this host's backups.",
        Text,
    ),
    f(
        "BACKUP_S3_ACCESS_KEY_ID",
        Backups,
        "S3 Access Key",
        "",
        Text,
    ),
    f(
        "BACKUP_S3_SECRET_ACCESS_KEY",
        Backups,
        "S3 Secret Key",
        "",
        Secret,
    ),
    f(
        "BACKUP_ONCALENDAR",
        Backups,
        "Schedule",
        "When the daily backup runs, as a systemd calendar time.",
        Text,
    ),
    f(
        "BACKUP_SERVER_DAYS",
        Backups,
        "Days Kept on This Server",
        "auto keeps 7 days with S3 and 14 without.",
        Number,
    ),
    f("BACKUP_S3_DAYS", Backups, "Days Kept in S3", "", Number),
    f(
        "ALERT_WEBHOOK_URL",
        Alerts,
        "Webhook",
        "An address that receives each alert as a POST request.",
        Secret,
    ),
    f(
        "ALERT_TELEGRAM_CHAT_ID",
        Alerts,
        "Telegram Chat ID",
        "The chat the alerts go to, with the webhook of a Telegram bot.",
        Text,
    ),
    f(
        "SERVER_TIMEZONE",
        Host,
        "Time Zone",
        "The server's clock and the times in its logs.",
        Text,
    ),
    f(
        "SSH_ALLOWED_CIDRS",
        Host,
        "SSH Allowed Addresses",
        "Addresses and networks that may connect over SSH, separated by spaces. Empty allows everyone, with keys only. coolify-rs's own address is always kept.",
        Addresses,
    ),
    f(
        "FAIL2BAN_IGNORE_IPS",
        Host,
        "Never Blocked",
        "Addresses fail2ban never blocks. coolify-rs's own address is added.",
        Addresses,
    ),
    f(
        "SWAP_SIZE_MB",
        Host,
        "Swap (MB)",
        "auto sizes swap from the server's memory.",
        Number,
    ),
    f(
        "MYSQL_PUBLIC_PORT",
        Advanced,
        "MySQL Port",
        "The port applications use for MySQL.",
        Number,
    ),
    f(
        "MYSQL_BIND_LOOPBACK",
        Advanced,
        "MySQL Only on This Server",
        "Publishes MySQL on 127.0.0.1 only.",
        Toggle,
    ),
    f(
        "MYSQL_REQUIRE_PRIMARY_KEY",
        Advanced,
        "MySQL Requires Primary Keys",
        "",
        Toggle,
    ),
    f(
        "MYSQL_BUFFER_POOL_PERCENT",
        Advanced,
        "MySQL Memory (%)",
        "The share of memory for MySQL's buffer pool. auto follows the capacity plan.",
        Number,
    ),
    f(
        "MYSQL_BUFFER_POOL_MB",
        Advanced,
        "MySQL Memory (MB)",
        "Overrides the share above.",
        Number,
    ),
    f(
        "MYSQL_MAX_CONNECTIONS",
        Advanced,
        "MySQL Connections",
        "",
        Number,
    ),
    f(
        "MYSQL_EXPECTED_DATABASES",
        Advanced,
        "MySQL Expected Databases",
        "",
        Number,
    ),
    f(
        "MYSQL_TABLES_PER_DATABASE",
        Advanced,
        "MySQL Tables per Database",
        "",
        Number,
    ),
    f(
        "MYSQL_IO_CAPACITY",
        Advanced,
        "MySQL I/O Capacity",
        "",
        Number,
    ),
    f(
        "MYSQL_BINLOG_EXPIRE_SECONDS",
        Advanced,
        "MySQL Change Log Kept (s)",
        "",
        Number,
    ),
    f(
        "POSTGRES_PUBLIC_PORT",
        Advanced,
        "PostgreSQL Port",
        "The port applications use for PostgreSQL.",
        Number,
    ),
    f(
        "POSTGRES_BIND_LOOPBACK",
        Advanced,
        "PostgreSQL Only on This Server",
        "Publishes PostgreSQL on 127.0.0.1 only.",
        Toggle,
    ),
    f(
        "POSTGRES_SHARED_BUFFERS_PERCENT",
        Advanced,
        "PostgreSQL Memory (%)",
        "auto follows the capacity plan.",
        Number,
    ),
    f(
        "POSTGRES_MAX_CONNECTIONS",
        Advanced,
        "PostgreSQL Connections",
        "",
        Number,
    ),
    f(
        "POSTGRES_ARCHIVE_TIMEOUT",
        Advanced,
        "PostgreSQL Change Log Interval (s)",
        "At most this long before changes reach the backup.",
        Number,
    ),
    f(
        "POSTGRES_FULL_BACKUP_WEEKDAY",
        Advanced,
        "PostgreSQL Full Backup Day",
        "1 is Monday, 7 is Sunday.",
        Number,
    ),
    f("REDIS_IMAGE", Advanced, "Redis Image", "", Text),
    f(
        "REDIS_MEMORY_MB",
        Advanced,
        "Redis Memory (MB)",
        "The default limit of a new Redis.",
        Number,
    ),
    f(
        "REDIS_PUBLIC_PORT_BASE",
        Advanced,
        "Redis First Port",
        "",
        Number,
    ),
    f("BACKUP_DIR", Advanced, "Backup Folder", "", Text),
    f(
        "BACKUP_MIN_FREE_PERCENT",
        Advanced,
        "Disk Kept Free (%)",
        "",
        Number,
    ),
    f(
        "BACKUP_EXCLUDE",
        Advanced,
        "Not Backed Up",
        "Databases left out of backups, separated by spaces.",
        Text,
    ),
    f(
        "BACKUP_NOTIFY_SUCCESS",
        Advanced,
        "Alert on Success",
        "Also sends an alert when a backup succeeds.",
        Toggle,
    ),
    f(
        "MAINTENANCE_ONCALENDAR",
        Advanced,
        "Maintenance Window",
        "When updates and restarts run, as a systemd calendar time.",
        Text,
    ),
    Shown {
        options: &["auto", "always", "never"],
        ..f(
            "MAINTENANCE_RESTART",
            Advanced,
            "Restart in Maintenance",
            "auto restarts an engine when a changed configuration or a new patch image waits for it, always also restarts it every week, never leaves it running.",
            Choice,
        )
    },
    f(
        "MAINTENANCE_PULL_PATCHES",
        Advanced,
        "Update Images in Maintenance",
        "",
        Toggle,
    ),
    f(
        "MAINTENANCE_SLOWLOG_KEEP_DAYS",
        Advanced,
        "Slow Query Log Kept (days)",
        "",
        Number,
    ),
    f(
        "ALERT_REMIND_HOURS",
        Advanced,
        "Repeat Alerts (hours)",
        "",
        Number,
    ),
    f("ALERT_HOST_LABEL", Advanced, "Name in Alerts", "", Text),
    f(
        "WATCHDOG_MEMORY_PERCENT",
        Advanced,
        "Memory Alert (%)",
        "",
        Number,
    ),
    f(
        "WATCHDOG_DISK_PRUNE_PERCENT",
        Advanced,
        "Disk Cleanup (%)",
        "",
        Number,
    ),
    f(
        "WATCHDOG_DISK_CRITICAL_PERCENT",
        Advanced,
        "Disk Alert (%)",
        "",
        Number,
    ),
    f(
        "WATCHDOG_CONNECTION_PERCENT",
        Advanced,
        "Connections Alert (%)",
        "",
        Number,
    ),
    f(
        "WATCHDOG_BACKUP_MAX_AGE_HOURS",
        Advanced,
        "Backup Age Alert (hours)",
        "",
        Number,
    ),
    f(
        "WATCHDOG_WAL_ARCHIVE_MAX_AGE_MINUTES",
        Advanced,
        "Change Log Age Alert (minutes)",
        "",
        Number,
    ),
    f(
        "APT_UPGRADE",
        Advanced,
        "Upgrade Packages at Setup",
        "",
        Toggle,
    ),
    f(
        "DOCKER_LIVE_RESTORE",
        Advanced,
        "Keep Containers Running When Docker Restarts",
        "",
        Toggle,
    ),
    f(
        "DOCKERHUB_USERNAME",
        Advanced,
        "Docker Hub User",
        "Avoids Docker Hub's download limits.",
        Text,
    ),
    f("DOCKERHUB_TOKEN", Advanced, "Docker Hub Token", "", Secret),
    Shown {
        options: &["auto", "force", "off"],
        ..f(
            "SSH_HARDENING",
            Advanced,
            "Harden SSH",
            "auto hardens SSH when keys are set up for root, force hardens it anyway, off leaves it unchanged.",
            Choice,
        )
    },
    f(
        "FIREWALL_TRUSTED_INTERFACES",
        Advanced,
        "Trusted Interfaces",
        "Network interfaces the port guard leaves alone, separated by spaces.",
        Text,
    ),
    f(
        "DOCKER_ADDRESS_POOL_BASE",
        Advanced,
        "Docker Address Pool",
        "",
        Text,
    ),
    f(
        "DOCKER_ADDRESS_POOL_SIZE",
        Advanced,
        "Docker Network Size",
        "",
        Number,
    ),
];

fn field(k: &Key, s: &Shown) -> Field {
    Field {
        key: k.name,
        group: s.group,
        label: s.label,
        help: s.help,
        control: if k.secret { Control::Secret } else { s.control },
        options: s.options,
        default: k.default,
        editable: config::setting(k.name).is_some(),
        component: match k.name {
            "MANAGED_MYSQL_ENABLED" => Some(Module::Mysql),
            "MANAGED_POSTGRES_ENABLED" => Some(Module::Postgresql),
            _ => None,
        },
        offers_servers: matches!(k.name, "MYSQL_TRUSTED_SOURCES" | "POSTGRES_TRUSTED_SOURCES"),
    }
}

/// The settings of a host with this placement, in [`KEYS`] order (ADR 0021). The placement itself is coolify-rs's to
/// set, from the server.
pub fn fields(placement: Placement) -> Vec<Field> {
    KEYS.iter()
        .filter(|k| placement.offers(k.name))
        .filter_map(|k| SHOWN.iter().find(|s| s.key == k.name).map(|s| field(k, s)))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn all() -> Vec<Field> {
        let mut all = fields(Placement::Dedicated);
        all.extend(
            fields(Placement::Shared)
                .into_iter()
                .filter(|f| !Placement::Dedicated.offers(f.key)),
        );
        all
    }

    #[test]
    fn every_setting_appears_once_and_secrets_stay_secret() {
        let fields = all();
        let from_server = config::FROM_SERVER;
        assert_eq!(fields.len() + from_server.len(), KEYS.len());
        assert_eq!(SHOWN.len() + from_server.len(), KEYS.len());
        for k in KEYS.iter().filter(|k| !from_server.contains(&k.name)) {
            let f = fields.iter().find(|f| f.key == k.name).unwrap();
            assert_eq!(f.control == Control::Secret, k.secret, "{}", k.name);
            assert!(!f.label.is_empty());
        }
        let editable: Vec<&str> = fields
            .iter()
            .filter(|f| f.editable)
            .map(|f| f.key)
            .collect();
        assert_eq!(editable.len(), config::SETTINGS.len());
        assert!(!editable.contains(&"MANAGED_MYSQL_ENABLED"));
    }

    #[test]
    fn each_placement_sees_only_its_settings() {
        let dedicated: Vec<&str> = fields(Placement::Dedicated).iter().map(|f| f.key).collect();
        let shared: Vec<&str> = fields(Placement::Shared).iter().map(|f| f.key).collect();
        assert!(
            dedicated.contains(&"SSH_HARDENING") && !dedicated.contains(&"SHARED_MEMORY_PERCENT")
        );
        assert!(shared.contains(&"SHARED_MEMORY_PERCENT") && !shared.contains(&"SSH_HARDENING"));
        for k in config::DEDICATED_ONLY {
            assert!(!shared.contains(k), "{k}");
        }
        assert!(!dedicated.contains(&"HOST_PLACEMENT") && !shared.contains(&"HOST_PLACEMENT"));
    }

    #[test]
    fn every_choice_is_a_valid_value() {
        let facts = config::HostFacts {
            ram_mb: 7923,
            cpus: 4,
            disk_gb: 150,
        };
        for f in all().iter().filter(|f| f.control == Control::Choice) {
            for option in f.options {
                let env = config::HostEnv::parse(&format!("{}={option}\n", f.key)).unwrap();
                let problems = config::validate(&config::Config::resolve(&env, &facts));
                assert!(
                    problems.iter().all(|p| p.key.as_deref() != Some(f.key)),
                    "{}={option}: {problems:?}",
                    f.key
                );
            }
        }
    }
}
