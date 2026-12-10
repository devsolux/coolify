//! The configuration of a database host: `/etc/coolify-dbhost/host.env`.
//!
//! Reading the file (`HostEnv::parse`), its defaults and sizing (`Config::resolve`), and its rules (`validate`,
//! `is_source`, `is_host_name`, `valid_project_name`). Values stay strings, as in the file.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// The file's name in messages.
pub const FILE_NAME: &str = "host.env";

/// One setting: its name, its default, and whether it is a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub name: &'static str,
    pub default: &'static str,
    /// Never sent to coolify-rs's browser or stored by coolify-rs: only whether it is set.
    pub secret: bool,
}

const fn key(name: &'static str, default: &'static str) -> Key {
    Key {
        name,
        default,
        secret: false,
    }
}

const fn secret(name: &'static str) -> Key {
    Key {
        name,
        default: "",
        secret: true,
    }
}

/// Every setting, in the order `host.env` is written in.
pub const KEYS: &[Key] = &[
    key("HOST_PLACEMENT", "dedicated"),
    key("SHARED_MEMORY_PERCENT", "50"),
    key("PUBLIC_HOST", ""),
    key("MANAGED_MYSQL_ENABLED", "true"),
    key("MYSQL_TRUSTED_SOURCES", ""),
    key("MYSQL_PUBLIC_PORT", "25060"),
    key("MYSQL_BIND_LOOPBACK", "false"),
    key("MYSQL_REQUIRE_PRIMARY_KEY", "true"),
    key("MYSQL_BUFFER_POOL_PERCENT", "auto"),
    key("MYSQL_BUFFER_POOL_MB", "auto"),
    key("MYSQL_MAX_CONNECTIONS", "auto"),
    key("MYSQL_EXPECTED_DATABASES", "auto"),
    key("MYSQL_TABLES_PER_DATABASE", "200"),
    key("MYSQL_IO_CAPACITY", "2000"),
    key("MYSQL_BINLOG_EXPIRE_SECONDS", "259200"),
    key("MANAGED_POSTGRES_ENABLED", "true"),
    key("POSTGRES_VERSION", "18"),
    key("POSTGRES_TRUSTED_SOURCES", ""),
    key("POSTGRES_PUBLIC_PORT", "25061"),
    key("POSTGRES_BIND_LOOPBACK", "false"),
    key("POSTGRES_SHARED_BUFFERS_PERCENT", "auto"),
    key("POSTGRES_MAX_CONNECTIONS", "auto"),
    key("POSTGRES_ARCHIVE_TIMEOUT", "60"),
    key("POSTGRES_FULL_BACKUP_WEEKDAY", "7"),
    key("REDIS_IMAGE", "redis:8-alpine"),
    key("REDIS_MEMORY_MB", "auto"),
    key("REDIS_PUBLIC_PORT_BASE", "26379"),
    key("BACKUP_LOCAL_ENABLED", "false"),
    key("BACKUP_S3_ENABLED", "false"),
    key("BACKUP_ONCALENDAR", "*-*-* 02:00:00 UTC"),
    key("BACKUP_DIR", "/var/backups/coolify-dbhost"),
    key("BACKUP_SERVER_DAYS", "auto"),
    key("BACKUP_MIN_FREE_PERCENT", "20"),
    key("BACKUP_EXCLUDE", ""),
    key("BACKUP_NOTIFY_SUCCESS", "false"),
    key("BACKUP_S3_BUCKET", ""),
    key("BACKUP_S3_ACCESS_KEY_ID", ""),
    secret("BACKUP_S3_SECRET_ACCESS_KEY"),
    key("BACKUP_S3_ENDPOINT", "https://s3.hidrive.strato.com"),
    key("BACKUP_S3_REGION", "eu-central-1"),
    key("BACKUP_S3_PREFIX", "database-backups"),
    key("BACKUP_S3_DAYS", "49"),
    key("MAINTENANCE_ONCALENDAR", "Sun *-*-* 03:30:00 UTC"),
    key("MAINTENANCE_RESTART", "auto"),
    key("MAINTENANCE_PULL_PATCHES", "true"),
    key("MAINTENANCE_SLOWLOG_KEEP_DAYS", "14"),
    secret("ALERT_WEBHOOK_URL"),
    key("ALERT_TELEGRAM_CHAT_ID", ""),
    key("ALERT_REMIND_HOURS", "6"),
    key("ALERT_HOST_LABEL", ""),
    key("WATCHDOG_MEMORY_PERCENT", "90"),
    key("WATCHDOG_DISK_PRUNE_PERCENT", "80"),
    key("WATCHDOG_DISK_CRITICAL_PERCENT", "92"),
    key("WATCHDOG_CONNECTION_PERCENT", "85"),
    key("WATCHDOG_BACKUP_MAX_AGE_HOURS", "26"),
    key("WATCHDOG_WAL_ARCHIVE_MAX_AGE_MINUTES", "30"),
    key("SERVER_TIMEZONE", "UTC"),
    key("APT_UPGRADE", "true"),
    key("SWAP_SIZE_MB", "auto"),
    key("DOCKER_LIVE_RESTORE", "true"),
    key("DOCKERHUB_USERNAME", ""),
    secret("DOCKERHUB_TOKEN"),
    key("SSH_ALLOWED_CIDRS", ""),
    key("SSH_HARDENING", "auto"),
    key("FAIL2BAN_IGNORE_IPS", ""),
    key("FIREWALL_TRUSTED_INTERFACES", ""),
    key("DOCKER_ADDRESS_POOL_BASE", "10.200.0.0/16"),
    key("DOCKER_ADDRESS_POOL_SIZE", "24"),
];

/// The settings that only configure the server itself. A shared host (ADR 0021) leaves the server to its owner and to
/// coolify-rs, so they are not offered there and must keep their defaults.
pub const DEDICATED_ONLY: &[&str] = &[
    "SERVER_TIMEZONE",
    "APT_UPGRADE",
    "SWAP_SIZE_MB",
    "DOCKER_LIVE_RESTORE",
    "SSH_ALLOWED_CIDRS",
    "SSH_HARDENING",
    "FAIL2BAN_IGNORE_IPS",
    "DOCKER_ADDRESS_POOL_BASE",
    "DOCKER_ADDRESS_POOL_SIZE",
];

/// The settings of a shared host only.
pub const SHARED_ONLY: &[&str] = &["SHARED_MEMORY_PERCENT"];

/// The settings coolify-rs sets itself, from the server: never in a form.
pub const FROM_SERVER: &[&str] = &["HOST_PLACEMENT"];

/// Where a database host runs (ADR 0021): on a server of its own, or beside coolify-rs on the server coolify-rs runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    Dedicated,
    Shared,
}

impl Placement {
    /// The placement a server gets: the server coolify-rs runs on is shared, every other server dedicated.
    pub fn of_server(coolify_server: bool) -> Placement {
        if coolify_server {
            Placement::Shared
        } else {
            Placement::Dedicated
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Placement::Dedicated => "dedicated",
            Placement::Shared => "shared",
        }
    }

    pub fn parse(s: &str) -> Option<Placement> {
        match s {
            "dedicated" => Some(Placement::Dedicated),
            "shared" => Some(Placement::Shared),
            _ => None,
        }
    }

    /// Whether a setting applies to a host of this placement.
    pub fn offers(self, key: &str) -> bool {
        match self {
            Placement::Dedicated => !SHARED_ONLY.contains(&key),
            Placement::Shared => !DEDICATED_ONLY.contains(&key),
        }
    }
}

/// The setting called `name`.
pub fn find(name: &str) -> Option<&'static Key> {
    KEYS.iter().find(|k| k.name == name)
}

/// What sizing reads from the server: its memory, its CPUs and its disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFacts {
    /// `MemTotal` in MB, as the kernel reports it (7923 on an 8 GB server).
    pub ram_mb: i64,
    pub cpus: i64,
    /// The size of `/` in GB.
    pub disk_gb: i64,
}

/// `v`, but at least `min` and at most `max`.
pub fn clamp(v: i64, min: i64, max: i64) -> i64 {
    let v = if v < min { min } else { v };
    if v > max { max } else { v }
}

/// A line of `host.env` that `HostEnv::parse` refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{FILE_NAME}:{}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// The values a file sets, before defaults. Later lines override earlier ones.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HostEnv {
    values: BTreeMap<&'static str, String>,
}

// Secrets live in the values: never print them.
impl fmt::Debug for HostEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostEnv")
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

static LINE_BLANK: LazyLock<Regex> = LazyLock::new(|| re(r"^[[:space:]]*(#.*)?$"));
static LINE_ASSIGN: LazyLock<Regex> = LazyLock::new(|| re(r"^[[:space:]]*([A-Z][A-Z0-9_]*)=(.*)$"));

/// A pattern of this module. They are constants, so a failure is a bug the unit tests catch.
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("pattern {pattern}: {e}"))
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r')
}

impl HostEnv {
    /// Parses `KEY=VALUE` lines, comments and blank lines. Values may be quoted; nothing is expanded.
    pub fn parse(text: &str) -> Result<HostEnv, ParseError> {
        let mut values = BTreeMap::new();
        let lines: Vec<&str> = text.split('\n').collect();
        for (i, raw) in lines.iter().enumerate() {
            let n = i + 1;
            // After a final newline there is no further line.
            if raw.is_empty() && n == lines.len() {
                break;
            }
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if LINE_BLANK.is_match(line) {
                continue;
            }
            let Some(caps) = LINE_ASSIGN.captures(line) else {
                return Err(ParseError {
                    line: n,
                    message: "expected KEY=VALUE with an upper-case key".into(),
                });
            };
            let name = caps.get(1).map_or("", |m| m.as_str());
            let Some(key) = find(name) else {
                return Err(ParseError {
                    line: n,
                    message: format!("{name} is not a setting of coolify-dbhost"),
                });
            };
            let value =
                unquote(caps.get(2).map_or("", |m| m.as_str())).map_err(|message| ParseError {
                    line: n,
                    message: message.into(),
                })?;
            values.insert(key.name, value);
        }
        Ok(HostEnv { values })
    }

    /// The value the file sets, if any.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// Sets a value. Unknown keys are ignored: [`find`] decides what is a setting.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        if let Some(k) = find(name) {
            self.values.insert(k.name, value.into());
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.values.remove(name);
    }

    /// The file as the agent writes it: every key it sets, in the order of [`KEYS`], one per line.
    pub fn render(&self) -> String {
        let mut out =
            String::from("# Written by coolify-dbhost. Change these settings in coolify-rs.\n");
        for k in KEYS {
            if let Some(v) = self.values.get(k.name) {
                out.push_str(&assignment(k.name, v));
                out.push('\n');
            }
        }
        out
    }
}

/// A `KEY=VALUE` line of `host.env`: quoted when a value holds a space, `#`, `*` or `?`.
pub fn assignment(key: &str, value: &str) -> String {
    if value
        .chars()
        .any(|c| is_space(c) || matches!(c, '#' | '*' | '?'))
    {
        format!("{key}=\"{value}\"")
    } else {
        format!("{key}={value}")
    }
}

/// The value part of a line: what its quotes hold, or else what comes before a comment, without the blanks around it.
fn unquote(raw: &str) -> Result<String, &'static str> {
    let v = raw.trim_start_matches(is_space);
    if let Some(rest) = v.strip_prefix('\'') {
        let end = rest.find('\'').ok_or("unterminated single quote")?;
        return Ok(rest[..end].to_owned());
    }
    if let Some(rest) = v.strip_prefix('"') {
        let end = rest.find('"').ok_or("unterminated double quote")?;
        return Ok(rest[..end].to_owned());
    }
    // Everything from the first blank that a `#` follows is a comment.
    let mut cut = v.len();
    let chars: Vec<(usize, char)> = v.char_indices().collect();
    for w in chars.windows(2) {
        if is_space(w[0].1) && w[1].1 == '#' {
            cut = w[0].0;
            break;
        }
    }
    let v = &v[..cut];
    if v.starts_with('#') {
        return Ok(String::new());
    }
    Ok(v.trim_end_matches(is_space).to_owned())
}

/// The settings with their defaults: every key has a value, and `auto` sizes are numbers.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    values: BTreeMap<&'static str, String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_map();
        for k in KEYS {
            let v = self.get(k.name);
            if k.secret {
                d.entry(&k.name, &if v.is_empty() { "" } else { "<set>" });
            } else {
                d.entry(&k.name, &v);
            }
        }
        d.finish()
    }
}

impl Config {
    /// The settings of `env` with the defaults, and the sizing of `apply_sizing` for `facts`. A key that is missing or
    /// empty gets its default.
    pub fn resolve(env: &HostEnv, facts: &HostFacts) -> Config {
        let mut values = BTreeMap::new();
        for k in KEYS {
            let v = env
                .get(k.name)
                .filter(|v| !v.is_empty())
                .unwrap_or(k.default);
            values.insert(k.name, v.to_owned());
        }
        let mut c = Config { values };
        c.apply_sizing(c.memory_mb(facts));
        // The copy on the server is for quick restores. Without S3 it is the only one and reaches further back.
        if c.get("BACKUP_SERVER_DAYS") == "auto" {
            let days = if c.s3_enabled() { "7" } else { "14" };
            c.put("BACKUP_SERVER_DAYS", days);
        }
        let endpoint = c.get("BACKUP_S3_ENDPOINT");
        let endpoint = endpoint.strip_suffix('/').unwrap_or(endpoint).to_owned();
        c.put("BACKUP_S3_ENDPOINT", &endpoint);
        let prefix = c.get("BACKUP_S3_PREFIX");
        let prefix = prefix.strip_prefix('/').unwrap_or(prefix);
        let prefix = prefix.strip_suffix('/').unwrap_or(prefix).to_owned();
        c.put("BACKUP_S3_PREFIX", &prefix);
        c
    }

    /// Sizes the values on `auto` from the RAM and the engines that are on.
    fn apply_sizing(&mut self, ram: i64) {
        let both = self.mysql_enabled() && self.postgres_enabled();
        if self.get("MYSQL_BUFFER_POOL_PERCENT") == "auto" {
            let p = if both {
                if ram < 12000 { 25 } else { 30 }
            } else {
                50
            };
            self.put("MYSQL_BUFFER_POOL_PERCENT", &p.to_string());
        }
        if self.get("POSTGRES_SHARED_BUFFERS_PERCENT") == "auto" {
            let p = if both {
                if ram < 12000 { 15 } else { 20 }
            } else {
                25
            };
            self.put("POSTGRES_SHARED_BUFFERS_PERCENT", &p.to_string());
        }
        if self.get("MYSQL_EXPECTED_DATABASES") == "auto" {
            self.put(
                "MYSQL_EXPECTED_DATABASES",
                &clamp(ram / 120, 20, 400).to_string(),
            );
        }
        // Memory limit of one Redis, in steps of 64 MB: 256 MB on 8 GB.
        if self.get("REDIS_MEMORY_MB") == "auto" {
            let mb = clamp((ram / 32 + 63) / 64 * 64, 128, 2048);
            self.put("REDIS_MEMORY_MB", &mb.to_string());
        }
        // A database server needs little swap: it only catches a peak instead of killing a database.
        if self.get("SWAP_SIZE_MB") == "auto" {
            self.put("SWAP_SIZE_MB", &clamp(ram / 4, 1024, 4096).to_string());
        }
    }

    fn put(&mut self, name: &'static str, value: &str) {
        self.values.insert(name, value.to_owned());
    }

    /// The value of a setting; empty for an unknown name.
    pub fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }

    /// A number, or 0 when the value is not one (validation refuses those first).
    pub fn int(&self, name: &str) -> i64 {
        self.get(name).parse().unwrap_or(0)
    }

    pub fn is_true(&self, name: &str) -> bool {
        self.get(name) == "true"
    }

    /// The space-separated words of a list setting.
    pub fn words(&self, name: &str) -> Vec<&str> {
        self.get(name).split_whitespace().collect()
    }

    /// Where the host runs. Anything but `dedicated` counts as shared: a shared host changes less of the server, so a
    /// value that `validate` refuses cannot lead to the dedicated hardening of the coolify-rs server.
    pub fn placement(&self) -> Placement {
        if self.get("HOST_PLACEMENT") == "dedicated" {
            Placement::Dedicated
        } else {
            Placement::Shared
        }
    }

    pub fn shared(&self) -> bool {
        self.placement() == Placement::Shared
    }

    /// The memory the databases are sized for, in MB: the whole server on a dedicated host, `SHARED_MEMORY_PERCENT` of
    /// it on a shared one.
    pub fn memory_mb(&self, facts: &HostFacts) -> i64 {
        match self.placement() {
            Placement::Dedicated => facts.ram_mb,
            Placement::Shared => facts.ram_mb * self.memory_percent() / 100,
        }
    }

    /// The share of the memory a shared host's databases are sized for, in percent (ADR 0021); 100 on a dedicated host.
    pub fn memory_percent(&self) -> i64 {
        match self.placement() {
            Placement::Dedicated => 100,
            Placement::Shared => clamp(self.int("SHARED_MEMORY_PERCENT"), 10, 80),
        }
    }

    pub fn mysql_enabled(&self) -> bool {
        self.is_true("MANAGED_MYSQL_ENABLED")
    }

    pub fn postgres_enabled(&self) -> bool {
        self.is_true("MANAGED_POSTGRES_ENABLED")
    }

    /// Whether S3 is configured: bucket and both keys.
    pub fn s3_configured(&self) -> bool {
        !self.get("BACKUP_S3_BUCKET").is_empty()
            && !self.get("BACKUP_S3_ACCESS_KEY_ID").is_empty()
            && !self.get("BACKUP_S3_SECRET_ACCESS_KEY").is_empty()
    }

    pub fn local_enabled(&self) -> bool {
        self.is_true("BACKUP_LOCAL_ENABLED")
    }

    pub fn s3_enabled(&self) -> bool {
        self.is_true("BACKUP_S3_ENABLED")
    }

    pub fn backups_enabled(&self) -> bool {
        self.local_enabled() || self.s3_enabled()
    }

    /// Where backups go, as text: S3, this server, both, or off.
    pub fn backup_targets(&self) -> &'static str {
        match (self.local_enabled(), self.s3_enabled()) {
            (true, true) => "S3 and this server",
            (false, true) => "S3",
            (true, false) => "this server",
            (false, false) => "off",
        }
    }

    /// Every value, secrets as `{"set": bool}`, for coolify-rs.
    pub fn redacted(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut out = serde_json::Map::new();
        for k in KEYS {
            let v = self.get(k.name);
            let shown = if k.secret {
                serde_json::json!({ "set": !v.is_empty() })
            } else {
                serde_json::Value::String(v.to_owned())
            };
            out.insert(k.name.to_owned(), shown);
        }
        out
    }
}

/// One refusal of `validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// The setting the message is about, for the form.
    pub key: Option<String>,
    pub message: String,
}

impl Problem {
    pub fn at(key: &str, message: String) -> Problem {
        Problem {
            key: Some(key.to_owned()),
            message,
        }
    }
}

/// The pattern checks, in a fixed order: the key, the pattern its value must match, and what the refusal says it
/// expects.
const CHECKS: &[(&str, &str, &str)] = &[
    (
        "HOST_PLACEMENT",
        r"^(dedicated|shared)$",
        "dedicated or shared",
    ),
    (
        "SHARED_MEMORY_PERCENT",
        r"^([1-7][0-9]|80)$",
        "a percentage from 10 to 80",
    ),
    (
        "BACKUP_SERVER_DAYS",
        r"^[1-9][0-9]{0,3}$",
        "auto or whole days",
    ),
    ("BACKUP_S3_DAYS", r"^[1-9][0-9]{0,3}$", "whole days"),
    (
        "BACKUP_DIR",
        r"^/[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)+$",
        "an absolute path below another directory",
    ),
    ("BACKUP_MIN_FREE_PERCENT", r"^([5-9]|[1-4][0-9])$", "5-49"),
    (
        "BACKUP_EXCLUDE",
        r"^[A-Za-z0-9_.*?/ -]*$",
        "space separated names, * and ? are allowed",
    ),
    (
        "MYSQL_BUFFER_POOL_PERCENT",
        r"^([3-9]|[1-7][0-9]|80)$",
        "auto or 3-80",
    ),
    (
        "MYSQL_BUFFER_POOL_MB",
        r"^(auto|[1-9][0-9]{2,6})$",
        "auto or megabytes",
    ),
    (
        "MYSQL_MAX_CONNECTIONS",
        r"^(auto|[1-9][0-9]{1,4})$",
        "auto or a number",
    ),
    (
        "MYSQL_EXPECTED_DATABASES",
        r"^[1-9][0-9]{0,4}$",
        "auto or a number",
    ),
    (
        "MYSQL_TABLES_PER_DATABASE",
        r"^[1-9][0-9]{0,3}$",
        "a number",
    ),
    (
        "MYSQL_PUBLIC_PORT",
        r"^[1-9][0-9]{3,4}$",
        "a port above 1023",
    ),
    ("MYSQL_IO_CAPACITY", r"^[1-9][0-9]{2,5}$", "a number"),
    (
        "MYSQL_BINLOG_EXPIRE_SECONDS",
        r"^[1-9][0-9]{3,7}$",
        "seconds",
    ),
    ("POSTGRES_VERSION", r"^(16|17|18)$", "16, 17 or 18"),
    (
        "POSTGRES_PUBLIC_PORT",
        r"^[1-9][0-9]{3,4}$",
        "a port above 1023",
    ),
    (
        "POSTGRES_SHARED_BUFFERS_PERCENT",
        r"^([3-9]|[1-3][0-9]|40)$",
        "auto or 3-40",
    ),
    (
        "POSTGRES_MAX_CONNECTIONS",
        r"^(auto|[1-9][0-9]{1,4})$",
        "auto or a number",
    ),
    (
        "POSTGRES_ARCHIVE_TIMEOUT",
        r"^([1-9][0-9]{1,3})$",
        "seconds, 10-9999",
    ),
    (
        "POSTGRES_FULL_BACKUP_WEEKDAY",
        r"^[1-7]$",
        "1 (Monday) to 7 (Sunday)",
    ),
    (
        "REDIS_IMAGE",
        r"^(redis|valkey/valkey):[0-9][A-Za-z0-9._-]*$",
        "redis:TAG or valkey/valkey:TAG with a version",
    ),
    ("REDIS_MEMORY_MB", r"^[1-9][0-9]{1,5}$", "auto or megabytes"),
    (
        "REDIS_PUBLIC_PORT_BASE",
        r"^[1-9][0-9]{3,4}$",
        "a port above 1023",
    ),
    (
        "MAINTENANCE_RESTART",
        r"^(auto|always|never)$",
        "auto, always or never",
    ),
    (
        "MAINTENANCE_SLOWLOG_KEEP_DAYS",
        r"^[1-9][0-9]{0,2}$",
        "days",
    ),
    ("SSH_HARDENING", r"^(auto|force|off)$", "auto, force or off"),
    (
        "SWAP_SIZE_MB",
        r"^(auto|0|[1-9][0-9]{2,5})$",
        "auto, 0 or megabytes",
    ),
    (
        "BACKUP_S3_ENDPOINT",
        r"^https://[A-Za-z0-9.-]+(:[0-9]+)?$",
        "an https URL without a path",
    ),
    ("BACKUP_S3_REGION", r"^[a-z0-9-]+$", "region name"),
    (
        "BACKUP_S3_PREFIX",
        r"^[A-Za-z0-9._/-]+$",
        "object key prefix",
    ),
    (
        "BACKUP_S3_ACCESS_KEY_ID",
        r"^[A-Za-z0-9/+=_.-]*$",
        "letters, digits and /+=_.-",
    ),
    (
        "BACKUP_S3_SECRET_ACCESS_KEY",
        r"^[A-Za-z0-9/+=_.-]*$",
        "letters, digits and /+=_.-",
    ),
    (
        "FIREWALL_TRUSTED_INTERFACES",
        r"^[A-Za-z0-9_.+ -]*$",
        "interface names",
    ),
    ("WATCHDOG_MEMORY_PERCENT", r"^[5-9][0-9]$", "50-99"),
    ("WATCHDOG_DISK_PRUNE_PERCENT", r"^[1-9][0-9]$", "10-99"),
    ("WATCHDOG_DISK_CRITICAL_PERCENT", r"^[1-9][0-9]$", "10-99"),
    ("WATCHDOG_CONNECTION_PERCENT", r"^[1-9][0-9]$", "10-99"),
    (
        "WATCHDOG_BACKUP_MAX_AGE_HOURS",
        r"^[1-9][0-9]{0,3}$",
        "hours",
    ),
    (
        "WATCHDOG_WAL_ARCHIVE_MAX_AGE_MINUTES",
        r"^[1-9][0-9]{0,3}$",
        "minutes",
    ),
    ("ALERT_REMIND_HOURS", r"^[1-9][0-9]{0,2}$", "hours"),
    ("ALERT_TELEGRAM_CHAT_ID", r"^[0-9@A-Za-z_-]*$", "a chat id"),
    (
        "DOCKERHUB_USERNAME",
        r"^[A-Za-z0-9_-]*$",
        "a Docker Hub user name",
    ),
    ("DOCKER_ADDRESS_POOL_BASE", r"^[0-9.]+/[0-9]{1,2}$", "CIDR"),
    ("DOCKER_ADDRESS_POOL_SIZE", r"^(1[6-9]|2[0-8])$", "16-28"),
    ("SERVER_TIMEZONE", r"^[A-Za-z0-9_+/-]+$", "time zone name"),
    (
        "MAINTENANCE_ONCALENDAR",
        r"^[A-Za-z0-9 *,:/.~-]+$",
        "systemd calendar expression",
    ),
    (
        "BACKUP_ONCALENDAR",
        r"^[A-Za-z0-9 *,:/.~-]+$",
        "systemd calendar expression",
    ),
];

/// The booleans: exactly `true` or `false`.
const BOOLEANS: &[&str] = &[
    "DOCKER_LIVE_RESTORE",
    "MANAGED_MYSQL_ENABLED",
    "MANAGED_POSTGRES_ENABLED",
    "BACKUP_LOCAL_ENABLED",
    "BACKUP_S3_ENABLED",
    "APT_UPGRADE",
    "MYSQL_BIND_LOOPBACK",
    "POSTGRES_BIND_LOOPBACK",
    "MYSQL_REQUIRE_PRIMARY_KEY",
    "MAINTENANCE_PULL_PATCHES",
    "BACKUP_NOTIFY_SUCCESS",
];

static CHECK_PATTERNS: LazyLock<Vec<Regex>> =
    LazyLock::new(|| CHECKS.iter().map(|(_, p, _)| re(p)).collect());
static BOOLEAN: LazyLock<Regex> = LazyLock::new(|| re(r"^(true|false)$"));
static HOST_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,}$"));
static BUCKET: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$"));
static IPV4: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]{1,3}(\.[0-9]{1,3}){3}$"));
static IPV6: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9a-fA-F:]+$"));
static BITS: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]{1,3}$"));

/// Whether `v` is a lower-case DNS name with at least two labels.
pub fn is_host_name(v: &str) -> bool {
    HOST_NAME.is_match(v)
}

/// Whether `v` is an IPv4 or IPv6 address or network, at most a /8 (IPv4) or /16 (IPv6): never the whole internet, also
/// not in two halves.
pub fn is_source(v: &str) -> bool {
    let (ip, bits) = match v.split_once('/') {
        Some((ip, bits)) => (ip, Some(bits)),
        None => (v, None),
    };
    let max = if IPV4.is_match(ip) {
        if !ip
            .split('.')
            .all(|p| p.parse::<u32>().is_ok_and(|n| n <= 255))
        {
            return false;
        }
        32
    } else if IPV6.is_match(ip) && ip.matches(':').count() >= 2 && !ip.contains(":::") {
        128
    } else {
        return false;
    };
    match bits {
        None => true,
        Some(b) => {
            BITS.is_match(b)
                && b.parse::<u32>()
                    .is_ok_and(|n| n >= if max == 32 { 8 } else { 16 } && n <= max)
        }
    }
}

/// Every refusal, in a fixed order. Empty means valid.
pub fn validate(c: &Config) -> Vec<Problem> {
    let mut errors = Vec::new();
    for ((key, _, expected), pattern) in CHECKS.iter().zip(CHECK_PATTERNS.iter()) {
        if !pattern.is_match(c.get(key)) {
            errors.push(Problem::at(
                key,
                format!("{key} is invalid (expected: {expected})"),
            ));
        }
    }
    let public_host = c.get("PUBLIC_HOST");
    if !public_host.is_empty() && !is_host_name(public_host) {
        errors.push(Problem::at(
            "PUBLIC_HOST",
            format!("PUBLIC_HOST='{public_host}' is not a lower-case host name"),
        ));
    }
    for key in ["MYSQL_TRUSTED_SOURCES", "POSTGRES_TRUSTED_SOURCES"] {
        for v in c.words(key) {
            if !is_source(v) {
                errors.push(Problem::at(
                    key,
                    format!(
                        "{key}: '{v}' is not an IP address or network (a /0 network is refused)"
                    ),
                ));
            }
        }
    }
    for key in ["SSH_ALLOWED_CIDRS", "FAIL2BAN_IGNORE_IPS"] {
        for v in c.words(key) {
            if !is_source(v) {
                errors.push(Problem::at(
                    key,
                    format!("{key}: '{v}' is not an IP address or network"),
                ));
            }
        }
    }
    if !(c.get("MYSQL_TRUSTED_SOURCES").is_empty() && c.get("POSTGRES_TRUSTED_SOURCES").is_empty())
        && public_host.is_empty()
    {
        errors.push(Problem::at(
            "PUBLIC_HOST",
            "trusted sources need PUBLIC_HOST: clients verify it against the server certificate"
                .into(),
        ));
    }
    if c.get("MYSQL_PUBLIC_PORT") == c.get("POSTGRES_PUBLIC_PORT") {
        errors.push(Problem::at(
            "POSTGRES_PUBLIC_PORT",
            "MYSQL_PUBLIC_PORT and POSTGRES_PUBLIC_PORT must differ".into(),
        ));
    }
    for key in [
        "MYSQL_PUBLIC_PORT",
        "POSTGRES_PUBLIC_PORT",
        "REDIS_PUBLIC_PORT_BASE",
    ] {
        let v = c.get(key);
        if !v.is_empty()
            && v.bytes().all(|b| b.is_ascii_digit())
            && v.parse::<u64>().is_ok_and(|n| n > 65000)
        {
            errors.push(Problem::at(key, format!("{key} must be 65000 or lower")));
        }
    }
    let any_s3 = !(c.get("BACKUP_S3_BUCKET").is_empty()
        && c.get("BACKUP_S3_ACCESS_KEY_ID").is_empty()
        && c.get("BACKUP_S3_SECRET_ACCESS_KEY").is_empty());
    if any_s3 && !c.s3_configured() {
        errors.push(Problem::at(
            "BACKUP_S3_BUCKET",
            "BACKUP_S3_BUCKET, BACKUP_S3_ACCESS_KEY_ID and BACKUP_S3_SECRET_ACCESS_KEY belong together: set all three or none"
                .into(),
        ));
    }
    if c.s3_enabled() && !c.s3_configured() {
        errors.push(Problem::at(
            "BACKUP_S3_ENABLED",
            "BACKUP_S3_ENABLED=true needs BACKUP_S3_BUCKET, BACKUP_S3_ACCESS_KEY_ID and BACKUP_S3_SECRET_ACCESS_KEY".into(),
        ));
    }
    let digits = |k: &str| {
        let v = c.get(k);
        !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
    };
    if c.s3_enabled()
        && c.local_enabled()
        && digits("BACKUP_SERVER_DAYS")
        && digits("BACKUP_S3_DAYS")
        && c.int("BACKUP_S3_DAYS") < c.int("BACKUP_SERVER_DAYS")
    {
        errors.push(Problem::at(
            "BACKUP_S3_DAYS",
            "BACKUP_S3_DAYS must not be smaller than BACKUP_SERVER_DAYS".into(),
        ));
    }
    let bucket = c.get("BACKUP_S3_BUCKET");
    if !bucket.is_empty() && !BUCKET.is_match(bucket) {
        errors.push(Problem::at(
            "BACKUP_S3_BUCKET",
            format!("BACKUP_S3_BUCKET='{bucket}' is not a valid bucket name"),
        ));
    }
    for key in BOOLEANS {
        if !BOOLEAN.is_match(c.get(key)) {
            errors.push(Problem::at(
                key,
                format!("{key} is invalid (expected: true or false)"),
            ));
        }
    }
    let endpoint = c.get("BACKUP_S3_ENDPOINT");
    if matches!(
        endpoint,
        "https://strato.com"
            | "https://www.strato.com"
            | "https://strato.de"
            | "https://www.strato.de"
    ) {
        errors.push(Problem::at(
            "BACKUP_S3_ENDPOINT",
            format!(
                "BACKUP_S3_ENDPOINT='{endpoint}' is the STRATO website, not the S3 API; use https://s3.hidrive.strato.com"
            ),
        ));
    }
    errors
}

/// The line that ends the refusals: how many values to fix.
pub fn summary(problems: &[Problem]) -> String {
    format!(
        "fix {} configuration value(s) and run again",
        problems.len()
    )
}

/// The reserved names: system schemas, roles and containers.
static RESERVED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(mysql|sys|root|managed|admin|postgres|postgresql|redis|template0|template1|public|information-schema|performance-schema|pg-.*|dbhost.*)$",
    )
});
static PROJECT_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[a-z][a-z0-9]{1,15}(-[a-z0-9]{1,15}){0,2}$"));

/// Whether `name` is a project name: a lower-case letter first, then letters and digits, in up to three parts joined by
/// `-`; at most 24 characters, and not a reserved name.
pub fn valid_project_name(name: &str) -> bool {
    PROJECT_NAME.is_match(name) && name.len() <= 24 && !RESERVED.is_match(name)
}

/// What the configuration step and the settings page may set, with the components that run again when it changes. Every
/// value also matches [`SAFE_TEXT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    pub key: &'static str,
    pub pattern: &'static str,
    pub modules: &'static [Module],
}

/// The setup components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Module {
    Preflight,
    Harden,
    Mysql,
    Postgresql,
    Redis,
    Backups,
    Monitoring,
}

impl Module {
    /// In the order a setup runs them.
    pub const ALL: [Module; 7] = [
        Module::Preflight,
        Module::Harden,
        Module::Mysql,
        Module::Postgresql,
        Module::Redis,
        Module::Backups,
        Module::Monitoring,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Module::Preflight => "preflight",
            Module::Harden => "harden",
            Module::Mysql => "mysql",
            Module::Postgresql => "postgresql",
            Module::Redis => "redis",
            Module::Backups => "backups",
            Module::Monitoring => "monitoring",
        }
    }

    pub fn parse(s: &str) -> Option<Module> {
        Module::ALL.into_iter().find(|m| m.as_str() == s)
    }

    /// What running the component does, as the review before setup lists it.
    pub fn description(self) -> &'static str {
        match self {
            Module::Preflight => {
                "Checks the server again with these settings: ports, DNS, the clock and S3."
            }
            Module::Harden => {
                "Sets up Docker, the firewall and the port guard, fail2ban, SSH, swap, the clock, journald and automatic security updates. If coolify-rs cannot connect after the firewall or SSH change, the server puts the old settings back within two minutes."
            }
            Module::Mysql => {
                "Sets up MySQL 8.4 with TLS, its system accounts and the databases of every project."
            }
            Module::Postgresql => {
                "Sets up PostgreSQL with TLS, its archive for recovery to a point in time and the databases of every project."
            }
            Module::Redis => "Sets up the Redis of every project, each in a container of its own.",
            Module::Backups => {
                "Sets up the backup key, the repositories on this server and in S3, and the timers that back up and check."
            }
            Module::Monitoring => {
                "Sets up the health checks, the alerts and the maintenance window."
            }
        }
    }

    /// What running the component does on a host of this placement (ADR 0021).
    pub fn description_for(self, placement: Placement) -> &'static str {
        match (self, placement) {
            (Module::Harden, Placement::Shared) => {
                "Installs the tools the agent lacks, reserves its ports and puts its own ports behind the port guard. SSH, the firewall, Docker's settings, kernel parameters and package updates stay as they are, and Docker is not restarted."
            }
            _ => self.description(),
        }
    }

    /// The name on screen ("Run MySQL Setup Again").
    pub fn title(self) -> &'static str {
        match self {
            Module::Preflight => "Server Check",
            Module::Harden => "Server Hardening",
            Module::Mysql => "MySQL",
            Module::Postgresql => "PostgreSQL",
            Module::Redis => "Redis",
            Module::Backups => "Backups",
            Module::Monitoring => "Monitoring",
        }
    }
}

const BACKUP_MODULES: &[Module] = &[Module::Backups, Module::Monitoring];

/// Every setting the configuration step and the settings page may set.
pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "BACKUP_LOCAL_ENABLED",
        pattern: r"true|false",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_ENABLED",
        pattern: r"true|false",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_ONCALENDAR",
        pattern: r"[A-Za-z0-9 *,:/.~-]{3,60}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_SERVER_DAYS",
        pattern: r"auto|[1-9][0-9]{0,3}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_DAYS",
        pattern: r"[1-9][0-9]{0,3}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_MIN_FREE_PERCENT",
        pattern: r"[5-9]|[1-4][0-9]",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_EXCLUDE",
        pattern: r"[A-Za-z0-9_.*?/ -]{0,400}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_NOTIFY_SUCCESS",
        pattern: r"true|false",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_ENDPOINT",
        pattern: r"https://[A-Za-z0-9.-]+(:[0-9]{1,5})?",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_REGION",
        pattern: r"[a-z0-9-]{1,40}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_BUCKET",
        pattern: r"([a-z0-9][a-z0-9.-]{1,61}[a-z0-9])?",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_PREFIX",
        pattern: r"[A-Za-z0-9._/-]{1,200}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_ACCESS_KEY_ID",
        pattern: r"[A-Za-z0-9/+=_.-]{0,200}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "BACKUP_S3_SECRET_ACCESS_KEY",
        pattern: r"[A-Za-z0-9/+=_.-]{0,200}",
        modules: BACKUP_MODULES,
    },
    Setting {
        key: "PUBLIC_HOST",
        pattern: r"(([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,})?",
        modules: &[Module::Mysql, Module::Postgresql, Module::Redis],
    },
    Setting {
        key: "MYSQL_TRUSTED_SOURCES",
        pattern: r"[0-9a-fA-F.:/ ]{0,600}",
        modules: &[Module::Mysql],
    },
    Setting {
        key: "SHARED_MEMORY_PERCENT",
        pattern: r"[1-7][0-9]|80",
        modules: &[Module::Mysql, Module::Postgresql],
    },
    Setting {
        key: "MYSQL_BUFFER_POOL_PERCENT",
        pattern: r"auto|[3-9]|[1-7][0-9]|80",
        modules: &[Module::Mysql],
    },
    Setting {
        key: "MYSQL_MAX_CONNECTIONS",
        pattern: r"auto|[1-9][0-9]{1,4}",
        modules: &[Module::Mysql],
    },
    Setting {
        key: "POSTGRES_TRUSTED_SOURCES",
        pattern: r"[0-9a-fA-F.:/ ]{0,600}",
        modules: &[Module::Postgresql],
    },
    Setting {
        key: "POSTGRES_SHARED_BUFFERS_PERCENT",
        pattern: r"auto|[3-9]|[1-3][0-9]|40",
        modules: &[Module::Postgresql],
    },
    Setting {
        key: "POSTGRES_MAX_CONNECTIONS",
        pattern: r"auto|[1-9][0-9]{1,4}",
        modules: &[Module::Postgresql],
    },
    Setting {
        key: "POSTGRES_ARCHIVE_TIMEOUT",
        pattern: r"[1-9][0-9]{1,3}",
        modules: &[Module::Postgresql],
    },
    Setting {
        key: "REDIS_MEMORY_MB",
        pattern: r"auto|[1-9][0-9]{1,5}",
        modules: &[],
    },
    Setting {
        key: "ALERT_WEBHOOK_URL",
        pattern: r#"(https://[^\s"'\\$`]{5,400})?"#,
        modules: &[Module::Monitoring],
    },
    Setting {
        key: "ALERT_TELEGRAM_CHAT_ID",
        pattern: r"[0-9@A-Za-z_-]{0,64}",
        modules: &[Module::Monitoring],
    },
    Setting {
        key: "WATCHDOG_MEMORY_PERCENT",
        pattern: r"[5-9][0-9]",
        modules: &[Module::Monitoring],
    },
    Setting {
        key: "WATCHDOG_DISK_PRUNE_PERCENT",
        pattern: r"[1-9][0-9]",
        modules: &[Module::Monitoring],
    },
];

/// The setting the settings page may change.
pub fn setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// Never in a value of `host.env`: line breaks, quotes, backslashes and anything a shell would expand.
pub const SAFE_TEXT: &str = r#"[^\r\n"'\\$`]{0,600}"#;

static SAFE: LazyLock<Regex> = LazyLock::new(|| re(&format!("^(?:{SAFE_TEXT})$")));

/// Whether a value may go into `host.env` at all.
pub fn safe_text(v: &str) -> bool {
    SAFE.is_match(v)
}

/// Whether `value` is allowed for the settings page's `key`: the checks of a `settings_set` request.
pub fn setting_allowed(key: &str, value: &str) -> Result<(), String> {
    let Some(s) = setting(key) else {
        return Err(format!("invalid value for {key}"));
    };
    let pattern = re(&format!("^(?:{})$", s.pattern));
    if !safe_text(value) || !pattern.is_match(value) {
        return Err(format!("invalid value for {key}"));
    }
    if key.ends_with("_SOURCES") {
        for item in value.split_whitespace() {
            if !is_source(item) {
                return Err(format!(
                    "'{item}' is not an IP address or network (a /0 network is refused)"
                ));
            }
        }
    }
    Ok(())
}

/// The components a set of changed keys runs again, in the order a setup runs them.
pub fn modules_for<'a>(keys: impl IntoIterator<Item = &'a str>) -> Vec<Module> {
    let mut wanted = std::collections::BTreeSet::new();
    for k in keys {
        if let Some(s) = setting(k) {
            wanted.extend(s.modules.iter().copied());
        }
    }
    Module::ALL
        .into_iter()
        .filter(|m| wanted.contains(m))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const CLOUD_8: HostFacts = HostFacts {
        ram_mb: 7923,
        cpus: 4,
        disk_gb: 150,
    };

    fn config(text: &str, facts: &HostFacts) -> Config {
        Config::resolve(&HostEnv::parse(text).unwrap(), facts)
    }

    fn messages(c: &Config) -> Vec<String> {
        validate(c).into_iter().map(|p| p.message).collect()
    }

    #[test]
    fn every_pattern_compiles() {
        let _ = &*CHECK_PATTERNS;
        for s in SETTINGS {
            let _ = re(&format!("^(?:{})$", s.pattern));
        }
        assert!(LINE_ASSIGN.is_match("A=1") && LINE_BLANK.is_match("  # x"));
    }

    #[test]
    fn keys_are_unique_and_settings_are_keys() {
        let mut names: Vec<_> = KEYS.iter().map(|k| k.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), KEYS.len());
        for s in SETTINGS {
            assert!(find(s.key).is_some(), "{}", s.key);
        }
        assert!(find("S3_BUCKET").is_none());
        assert!(find("BACKUP_S3").is_none());
    }

    #[test]
    fn a_shared_host_is_sized_for_its_share_of_the_memory() {
        let dedicated = config("", &CLOUD_8);
        assert_eq!(dedicated.placement(), Placement::Dedicated);
        assert_eq!(dedicated.memory_mb(&CLOUD_8), 7923);
        let shared = config("HOST_PLACEMENT=shared\n", &CLOUD_8);
        assert!(shared.shared());
        assert_eq!(shared.memory_mb(&CLOUD_8), 3961);
        assert_eq!(shared.get("REDIS_MEMORY_MB"), "128");
        assert_eq!(dedicated.get("REDIS_MEMORY_MB"), "256");
        assert_eq!(shared.get("MYSQL_EXPECTED_DATABASES"), "33");
        let small = config("HOST_PLACEMENT=shared\nSHARED_MEMORY_PERCENT=5\n", &CLOUD_8);
        assert_eq!(small.memory_mb(&CLOUD_8), 792, "clamped to 10%");
        assert_eq!(
            messages(&small),
            ["SHARED_MEMORY_PERCENT is invalid (expected: a percentage from 10 to 80)"]
        );
        assert_eq!(
            (small.memory_percent(), dedicated.memory_percent()),
            (10, 100)
        );

        // The plan says what it is a share of, and a dedicated host's plan stays as it was.
        let plan = crate::capacity::plan(&shared, &CLOUD_8).unwrap();
        assert_eq!(
            plan.share,
            Some(crate::capacity::Share {
                server_ram: 7923,
                percent: 50
            })
        );
        assert_eq!((plan.ram, plan.system, plan.disk_system), (3961, 0, 10));
        let text = plan.text();
        assert!(
            text.starts_with(&format!(
                "Server: 7923 MB RAM, {} vCPU, {} GB disk, shared with Coolify\n\nMemory for the databases: 3961 MB (50%)\n",
                CLOUD_8.cpus, CLOUD_8.disk_gb
            )),
            "{text}"
        );
        assert!(
            !text.contains("swap") && !text.contains("System, Docker"),
            "{text}"
        );
        assert_eq!(serde_json::to_value(&plan).unwrap()["share"]["percent"], 50);
        let plan = crate::capacity::plan(&dedicated, &CLOUD_8).unwrap();
        assert_eq!(plan.share, None);
        assert!(serde_json::to_value(&plan).unwrap().get("share").is_none());
    }

    #[test]
    fn an_unknown_placement_is_refused_and_counts_as_shared() {
        let c = config("HOST_PLACEMENT=both\n", &CLOUD_8);
        assert!(c.shared());
        assert_eq!(
            messages(&c),
            ["HOST_PLACEMENT is invalid (expected: dedicated or shared)"]
        );
        assert_eq!(Placement::of_server(true), Placement::Shared);
        assert_eq!(Placement::of_server(false), Placement::Dedicated);
        assert!(!Placement::Shared.offers("SSH_HARDENING"));
        assert!(Placement::Shared.offers("SHARED_MEMORY_PERCENT"));
        assert!(!Placement::Dedicated.offers("SHARED_MEMORY_PERCENT"));
        for k in DEDICATED_ONLY.iter().chain(SHARED_ONLY).chain(FROM_SERVER) {
            assert!(find(k).is_some(), "{k}");
        }
    }

    #[test]
    fn parsing_reads_key_value_lines() {
        let env = HostEnv::parse(
            "# comment\n\n  PUBLIC_HOST=db.example.com  # trailing comment\nBACKUP_EXCLUDE=\"*_cache tmp_*\"\nALERT_HOST_LABEL='db one' ignored\nSERVER_TIMEZONE=#nothing\nREDIS_IMAGE=valkey/valkey:8#notacomment\r\n",
        )
        .unwrap();
        assert_eq!(env.get("PUBLIC_HOST"), Some("db.example.com"));
        assert_eq!(env.get("BACKUP_EXCLUDE"), Some("*_cache tmp_*"));
        assert_eq!(env.get("ALERT_HOST_LABEL"), Some("db one"));
        assert_eq!(env.get("SERVER_TIMEZONE"), Some(""));
        assert_eq!(env.get("REDIS_IMAGE"), Some("valkey/valkey:8#notacomment"));
    }

    #[test]
    fn parsing_refuses_malformed_lines() {
        let e = HostEnv::parse("PUBLIC_HOST=a\nlower=1\n").unwrap_err();
        assert_eq!(
            e.to_string(),
            "host.env:2: expected KEY=VALUE with an upper-case key"
        );
        let e = HostEnv::parse("S3_BUCKET=x\n").unwrap_err();
        assert_eq!(
            e.to_string(),
            "host.env:1: S3_BUCKET is not a setting of coolify-dbhost"
        );
        let e = HostEnv::parse("PUBLIC_HOST=a\nBACKUP_S3_BUCKETS=x\n").unwrap_err();
        assert_eq!(
            e.to_string(),
            "host.env:2: BACKUP_S3_BUCKETS is not a setting of coolify-dbhost"
        );
        let e = HostEnv::parse("PUBLIC_HOST='x\n").unwrap_err();
        assert_eq!(e.message, "unterminated single quote");
        let e = HostEnv::parse("PUBLIC_HOST=\"x\n").unwrap_err();
        assert_eq!(e.message, "unterminated double quote");
    }

    #[test]
    fn empty_values_take_the_default() {
        let c = config("MYSQL_PUBLIC_PORT=\nREDIS_IMAGE=''\n", &CLOUD_8);
        assert_eq!(c.get("MYSQL_PUBLIC_PORT"), "25060");
        assert_eq!(c.get("REDIS_IMAGE"), "redis:8-alpine");
        assert_eq!(c.get("BACKUP_DIR"), "/var/backups/coolify-dbhost");
        assert_eq!(c.get("BACKUP_S3_ENDPOINT"), "https://s3.hidrive.strato.com");
        assert_eq!(c.get("BACKUP_S3_REGION"), "eu-central-1");
    }

    #[test]
    fn sizing_on_a_cloud_8() {
        let c = config("", &CLOUD_8);
        assert_eq!(c.get("MYSQL_BUFFER_POOL_PERCENT"), "25");
        assert_eq!(c.get("POSTGRES_SHARED_BUFFERS_PERCENT"), "15");
        assert_eq!(c.get("MYSQL_EXPECTED_DATABASES"), "66");
        assert_eq!(c.get("REDIS_MEMORY_MB"), "256");
        assert_eq!(c.get("SWAP_SIZE_MB"), "1980");
        assert_eq!(c.get("BACKUP_SERVER_DAYS"), "14");
        assert!(validate(&c).is_empty(), "{:?}", validate(&c));
    }

    #[test]
    fn sizing_table() {
        // (ram, mysql, postgres) -> (pool %, shared %, databases, redis, swap)
        let cases = [
            (3700, true, true, ("25", "15", "30", "128", "1024")),
            (12000, true, true, ("30", "20", "100", "384", "3000")),
            (16000, true, false, ("50", "25", "133", "512", "4000")),
            (64000, false, true, ("50", "25", "400", "2048", "4096")),
            (2000, true, true, ("25", "15", "20", "128", "1024")),
        ];
        for (ram, mysql, pg, (pool, shared, dbs, redis, swap)) in cases {
            let text = format!("MANAGED_MYSQL_ENABLED={mysql}\nMANAGED_POSTGRES_ENABLED={pg}\n");
            let c = config(
                &text,
                &HostFacts {
                    ram_mb: ram,
                    cpus: 4,
                    disk_gb: 100,
                },
            );
            assert_eq!(
                (
                    c.get("MYSQL_BUFFER_POOL_PERCENT"),
                    c.get("POSTGRES_SHARED_BUFFERS_PERCENT"),
                    c.get("MYSQL_EXPECTED_DATABASES"),
                    c.get("REDIS_MEMORY_MB"),
                    c.get("SWAP_SIZE_MB")
                ),
                (pool, shared, dbs, redis, swap),
                "ram {ram}"
            );
        }
    }

    #[test]
    fn server_days_follow_s3() {
        let s3 = "BACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=bucket\nBACKUP_S3_ACCESS_KEY_ID=id\nBACKUP_S3_SECRET_ACCESS_KEY=secret\n";
        assert_eq!(config(s3, &CLOUD_8).get("BACKUP_SERVER_DAYS"), "7");
        assert_eq!(
            config("BACKUP_SERVER_DAYS=3\n", &CLOUD_8).get("BACKUP_SERVER_DAYS"),
            "3"
        );
    }

    #[test]
    fn endpoint_and_prefix_are_trimmed() {
        let c = config(
            "BACKUP_S3_ENDPOINT=https://s3.example.com/\nBACKUP_S3_PREFIX=/a/b/\n",
            &CLOUD_8,
        );
        assert_eq!(c.get("BACKUP_S3_ENDPOINT"), "https://s3.example.com");
        assert_eq!(c.get("BACKUP_S3_PREFIX"), "a/b");
    }

    #[test]
    fn sources() {
        for ok in [
            "203.0.113.7",
            "10.0.0.0/8",
            "2001:db8::1",
            "2001:db8::/32",
            "::1",
            "fd00::/16",
        ] {
            assert!(is_source(ok), "{ok}");
        }
        for bad in [
            "0.0.0.0/0",
            "0.0.0.0/1",
            "10.0.0.0/7",
            "256.1.1.1",
            "1.2.3",
            "::/0",
            "2001:db8::/15",
            "a:b",
            "1:::2",
            "example.com",
            "10.0.0.0/33",
            "2001:db8::/129",
            "10.0.0.0/",
            "10.0.0.0/08x",
        ] {
            assert!(!is_source(bad), "{bad}");
        }
        assert!(is_source("10.0.0.0/08"), "bash reads the bits as decimal");
    }

    #[test]
    fn host_names() {
        assert!(is_host_name("db.example.com"));
        assert!(is_host_name("a-b.example.co"));
        for bad in [
            "localhost",
            "DB.example.com",
            "-a.example.com",
            "a.example.c",
            "a..example.com",
            "a.example.com.",
        ] {
            assert!(!is_host_name(bad), "{bad}");
        }
    }

    #[test]
    fn validation_messages() {
        let cases: &[(&str, &[&str])] = &[
            (
                "BACKUP_S3_DAYS=0\n",
                &["BACKUP_S3_DAYS is invalid (expected: whole days)"],
            ),
            (
                "POSTGRES_VERSION=15\n",
                &["POSTGRES_VERSION is invalid (expected: 16, 17 or 18)"],
            ),
            (
                "MYSQL_BUFFER_POOL_PERCENT=90\n",
                &["MYSQL_BUFFER_POOL_PERCENT is invalid (expected: auto or 3-80)"],
            ),
            (
                "REDIS_IMAGE=redis:latest\n",
                &[
                    "REDIS_IMAGE is invalid (expected: redis:TAG or valkey/valkey:TAG with a version)",
                ],
            ),
            (
                "PUBLIC_HOST=DB.example.com\n",
                &["PUBLIC_HOST='DB.example.com' is not a lower-case host name"],
            ),
            (
                "MYSQL_TRUSTED_SOURCES=0.0.0.0/0\n",
                &[
                    "MYSQL_TRUSTED_SOURCES: '0.0.0.0/0' is not an IP address or network (a /0 network is refused)",
                    "trusted sources need PUBLIC_HOST: clients verify it against the server certificate",
                ],
            ),
            (
                "SSH_ALLOWED_CIDRS=nope\n",
                &["SSH_ALLOWED_CIDRS: 'nope' is not an IP address or network"],
            ),
            (
                "POSTGRES_PUBLIC_PORT=25060\n",
                &["MYSQL_PUBLIC_PORT and POSTGRES_PUBLIC_PORT must differ"],
            ),
            (
                "REDIS_PUBLIC_PORT_BASE=65001\n",
                &["REDIS_PUBLIC_PORT_BASE must be 65000 or lower"],
            ),
            (
                "BACKUP_S3_BUCKET=bucket\n",
                &[
                    "BACKUP_S3_BUCKET, BACKUP_S3_ACCESS_KEY_ID and BACKUP_S3_SECRET_ACCESS_KEY belong together: set all three or none",
                ],
            ),
            (
                "BACKUP_S3_ENABLED=true\n",
                &[
                    "BACKUP_S3_ENABLED=true needs BACKUP_S3_BUCKET, BACKUP_S3_ACCESS_KEY_ID and BACKUP_S3_SECRET_ACCESS_KEY",
                ],
            ),
            (
                "BACKUP_LOCAL_ENABLED=true\nBACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=bucket\nBACKUP_S3_ACCESS_KEY_ID=id\nBACKUP_S3_SECRET_ACCESS_KEY=s\nBACKUP_SERVER_DAYS=30\nBACKUP_S3_DAYS=10\n",
                &["BACKUP_S3_DAYS must not be smaller than BACKUP_SERVER_DAYS"],
            ),
            (
                "BACKUP_S3_BUCKET=A\nBACKUP_S3_ACCESS_KEY_ID=i\nBACKUP_S3_SECRET_ACCESS_KEY=s\n",
                &["BACKUP_S3_BUCKET='A' is not a valid bucket name"],
            ),
            (
                "APT_UPGRADE=yes\n",
                &["APT_UPGRADE is invalid (expected: true or false)"],
            ),
            (
                "BACKUP_S3_ENDPOINT=https://www.strato.com/\n",
                &[
                    "BACKUP_S3_ENDPOINT='https://www.strato.com' is the STRATO website, not the S3 API; use https://s3.hidrive.strato.com",
                ],
            ),
            (
                "BACKUP_S3_ENDPOINT=http://s3.example.com\n",
                &["BACKUP_S3_ENDPOINT is invalid (expected: an https URL without a path)"],
            ),
            (
                "BACKUP_DIR=/backups\n",
                &["BACKUP_DIR is invalid (expected: an absolute path below another directory)"],
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(messages(&config(text, &CLOUD_8)), *expected, "{text}");
        }
    }

    #[test]
    fn problems_name_their_field() {
        let p = validate(&config("POSTGRES_VERSION=15\n", &CLOUD_8));
        assert_eq!(p[0].key.as_deref(), Some("POSTGRES_VERSION"));
    }

    #[test]
    fn project_names() {
        for ok in ["shop", "my-shop", "a1", "ab-cd-ef", "abcdefghijklmnop"] {
            assert!(valid_project_name(ok), "{ok}");
        }
        for bad in [
            "a",
            "1shop",
            "Shop",
            "shop_",
            "shop-",
            "a-b-c-d",
            "mysql",
            "postgres",
            "pg-x",
            "dbhost",
            "dbhost2",
            "managed",
            "abcdefghijklmnopq",
            "abcdefghijklmno-abcdefghijklmno",
        ] {
            assert!(!valid_project_name(bad), "{bad}");
        }
    }

    #[test]
    fn rendering_quotes_values_that_need_it() {
        let mut env = HostEnv::default();
        env.set("BACKUP_ONCALENDAR", "*-*-* 02:00:00 UTC");
        env.set("PUBLIC_HOST", "db.example.com");
        env.set("UNKNOWN", "x");
        let text = env.render();
        assert!(text.contains("PUBLIC_HOST=db.example.com\n"));
        assert!(text.contains("BACKUP_ONCALENDAR=\"*-*-* 02:00:00 UTC\"\n"));
        assert!(!text.contains("UNKNOWN"));
        assert_eq!(HostEnv::parse(&text).unwrap(), env);
    }

    #[test]
    fn settings_allowlist() {
        assert!(setting_allowed("BACKUP_SERVER_DAYS", "auto").is_ok());
        assert!(setting_allowed("BACKUP_SERVER_DAYS", "0").is_err());
        assert!(setting_allowed("MANAGED_MYSQL_ENABLED", "false").is_err());
        assert!(setting_allowed("MYSQL_TRUSTED_SOURCES", "203.0.113.0/24 2001:db8::/32").is_ok());
        assert_eq!(
            setting_allowed("POSTGRES_TRUSTED_SOURCES", "0.0.0.0/0").unwrap_err(),
            "'0.0.0.0/0' is not an IP address or network (a /0 network is refused)"
        );
        assert!(setting_allowed("ALERT_WEBHOOK_URL", "https://hooks.slack.com/services/x").is_ok());
        assert!(setting_allowed("ALERT_WEBHOOK_URL", "https://x.example/$(id)").is_err());
        assert!(setting_allowed("BACKUP_EXCLUDE", "a\nb").is_err());
        assert_eq!(
            modules_for(["PUBLIC_HOST", "BACKUP_S3_DAYS", "REDIS_MEMORY_MB"]),
            vec![
                Module::Mysql,
                Module::Postgresql,
                Module::Redis,
                Module::Backups,
                Module::Monitoring
            ]
        );
        assert!(modules_for(["REDIS_MEMORY_MB"]).is_empty());
    }

    #[test]
    fn debug_hides_secrets() {
        let c = config(
            "BACKUP_S3_SECRET_ACCESS_KEY=topsecret\nALERT_WEBHOOK_URL=https://hooks.example/x\n",
            &CLOUD_8,
        );
        let shown = format!(
            "{c:?} {:?}",
            HostEnv::parse("DOCKERHUB_TOKEN=tok\n").unwrap()
        );
        assert!(
            !shown.contains("topsecret")
                && !shown.contains("hooks.example")
                && !shown.contains("tok\"")
        );
        let r = c.redacted();
        assert_eq!(
            r["BACKUP_S3_SECRET_ACCESS_KEY"],
            serde_json::json!({"set": true})
        );
        assert_eq!(r["DOCKERHUB_TOKEN"], serde_json::json!({"set": false}));
    }
}
