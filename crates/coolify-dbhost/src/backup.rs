//! Backups: the rules of database-deployer's `lib/backup.sh` and `bin/db-backup.sh` that need no I/O.
//!
//! Two tools, the same targets and the same key:
//! - restic keeps logical dumps of every database, the files of every Redis, and the configuration with its secrets.
//!   Repository "server" is `BACKUP_DIR/restic`, repository "s3" is `BACKUP_S3_PREFIX/restic` in the bucket.
//! - pgBackRest keeps physical backups of PostgreSQL and its WAL archive, for recovery to a point in time.
//!
//! One run is one snapshot per item and, last, a manifest (format 3). All of them carry the tags `run:RUN` and
//! `server:ID`; the manifest also `manifest` and its status. The names of the data (the tags, the items, the snapshot
//! host and the manifest) keep the deployer's spelling, so the repositories of a server moved from it continue.

use std::collections::BTreeSet;

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{Config, clamp};

/// The restic release, pulled once and tagged with a label, so a backup never depends on a registry and the image
/// cleanup leaves it alone.
pub const RESTIC_UPSTREAM: &str = "restic/restic:0.20.0";
pub const RESTIC_IMAGE: &str = "coolify-dbhost/restic:0.20.0";
/// The key of every repository: 64 hex characters, root-only. It is never part of a backup: it opens them.
pub const BACKUP_KEY: &str = "/etc/coolify-dbhost/backup.key";
/// Present once the user has confirmed a copy of the key outside the server.
pub const BACKUP_KEY_SAVED: &str = "/etc/coolify-dbhost/backup.key.saved";
/// The server's id in `server:ID`. Two servers that share a bucket and prefix would otherwise remove each other's
/// backups with their retention; the id travels with the files, so a recovered server continues the same line.
pub const SERVER_ID_FILE: &str = "/etc/coolify-dbhost/server-id";
pub const BACKUP_CACHE: &str = "/var/cache/coolify-dbhost/restic";
/// The host name of every snapshot (`--host`). A name of the data, so it keeps the deployer's spelling.
pub const BACKUP_HOST: &str = "database-deployer";
/// The Redis containers a run froze, one per line, so an interrupted run can let them go again.
pub const PAUSED_FILE: &str = "/run/coolify-dbhost-backup.paused";
/// The longest a Redis stays frozen while its files are copied.
pub const PAUSE_LIMIT_SECONDS: u64 = 120;
/// When the last complete backup reached every target, as Unix seconds, in the agent's state directory.
pub const LAST_SUCCESS_FILE: &str = "backup-last-success";
/// When the last check read the repositories and restored a database, as Unix seconds.
pub const LAST_VERIFIED_FILE: &str = "backup-last-verified";
/// Less than this in `BACKUP_DIR` and no run starts.
pub const MIN_FREE_MB: i64 = 2048;
/// The last 48 hours keep every run.
const RECENT_SECONDS: i64 = 172_800;
const DAY_SECONDS: i64 = 86_400;

/// `MYSQL_DUMP_OPTIONS`.
pub const MYSQL_DUMP_OPTIONS: &[&str] = &[
    "--single-transaction",
    "--routines",
    "--triggers",
    "--events",
    "--set-gtid-purged=OFF",
    "--quick",
    "--hex-blob",
    "--no-tablespaces",
    "--default-character-set=utf8mb4",
    "--max-allowed-packet=1G",
    "--tz-utc",
];

/// A restic repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repository {
    Server,
    S3,
}

impl Repository {
    pub fn as_str(self) -> &'static str {
        match self {
            Repository::Server => "server",
            Repository::S3 => "s3",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "server" => Some(Repository::Server),
            "s3" => Some(Repository::S3),
            _ => None,
        }
    }

    /// The pgBackRest repository with the same target.
    pub fn pgbackrest(self) -> u8 {
        match self {
            Repository::Server => 1,
            Repository::S3 => 2,
        }
    }
}

/// `restic_local_dir`.
pub fn local_dir(c: &Config) -> String {
    format!("{}/restic", c.get("BACKUP_DIR"))
}

/// `primary_repository`: where a run writes. On this server when it is on, from where it is copied to S3; otherwise
/// straight to S3. Without any target, the safety copies of a restore still go to this server.
pub fn primary(c: &Config) -> Repository {
    if !c.local_enabled() && c.s3_enabled() {
        Repository::S3
    } else {
        Repository::Server
    }
}

/// `repositories`: the ones in use, and an earlier one on this server that still holds backups.
pub fn repositories(c: &Config, server_repository_exists: bool) -> Vec<Repository> {
    let mut out = Vec::new();
    if c.s3_enabled() {
        out.push(Repository::S3);
    }
    if c.local_enabled() || server_repository_exists {
        out.push(Repository::Server);
    }
    out
}

/// Where a check and a point-in-time window read from: S3 when it is on, otherwise this server.
pub fn preferred(c: &Config) -> Repository {
    if c.s3_enabled() {
        Repository::S3
    } else {
        Repository::Server
    }
}

/// `s3_repository`.
pub fn s3_repository(c: &Config) -> String {
    format!(
        "s3:{}/{}/{}/restic",
        c.get("BACKUP_S3_ENDPOINT"),
        c.get("BACKUP_S3_BUCKET"),
        c.get("BACKUP_S3_PREFIX")
    )
}

/// `pgbr_repos`: pgBackRest's repositories, 1 on this server and 2 in S3.
pub fn pgbackrest_repos(c: &Config) -> Vec<u8> {
    let mut out = Vec::new();
    if c.local_enabled() {
        out.push(1);
    }
    if c.s3_enabled() {
        out.push(2);
    }
    out
}

/// `_pg_queue_max_gb`: `archive-push-queue-max`, 5% of the disk, 1 to 16 GB.
pub fn archive_queue_max_gb(disk_gb: i64) -> i64 {
    clamp(disk_gb * 5 / 100, 1, 16)
}

/// A usable backup key: what `pg_pgbackrest_conf` accepts.
pub fn valid_key(key: &str) -> bool {
    (32..=200).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=_.-".contains(&b))
}

/// `pg_pgbackrest_conf`: a repository for every backup target that is on, both encrypted with the backup key and
/// keeping full backups for the days of their target. `key` is `None` while backups are off. The file holds the key
/// and the S3 secret: mode 0400, owner 999.
pub fn pgbackrest_conf(c: &Config, key: Option<&str>, disk_gb: i64, pg1_path: &str) -> String {
    let key = key.unwrap_or_default();
    let mut out = format!(
        "# Generated by coolify-dbhost. Do not edit: change the settings in coolify-rs. Contains the backup key and the S3 secret.\n\
         [global]\n\
         process-max=2\n\
         compress-type=zst\n\
         start-fast=y\n\
         archive-async=y\n\
         spool-path=/var/spool/pgbackrest\n\
         archive-push-queue-max={queue}GB\n\
         archive-timeout=300\n\
         log-path=/var/log/pgbackrest\n\
         log-level-file=info\n\
         log-level-console=warn\n",
        queue = archive_queue_max_gb(disk_gb)
    );
    if c.local_enabled() {
        out.push_str(&format!(
            "\n# repo1: this server\n\
             repo1-path=/var/lib/pgbackrest\n\
             repo1-bundle=y\n\
             repo1-block=y\n\
             repo1-cipher-type=aes-256-cbc\n\
             repo1-cipher-pass={key}\n\
             repo1-retention-full-type=time\n\
             repo1-retention-full={days}\n",
            days = c.get("BACKUP_SERVER_DAYS")
        ));
    }
    if c.s3_enabled() {
        let endpoint = c.get("BACKUP_S3_ENDPOINT");
        let mut host = endpoint.strip_prefix("https://").unwrap_or(endpoint);
        let mut port = "";
        if let Some((h, p)) = host.rsplit_once(':') {
            host = h;
            port = p;
        }
        out.push_str(&format!(
            "\n# repo2: S3\n\
             repo2-type=s3\n\
             repo2-s3-endpoint={host}\n\
             repo2-s3-uri-style=path\n\
             repo2-s3-region={region}\n\
             repo2-s3-bucket={bucket}\n\
             repo2-s3-key={access}\n\
             repo2-s3-key-secret={secret}\n\
             repo2-path=/{prefix}/pgbackrest\n\
             repo2-bundle=y\n\
             repo2-block=y\n\
             repo2-cipher-type=aes-256-cbc\n\
             repo2-cipher-pass={key}\n\
             repo2-retention-full-type=time\n\
             repo2-retention-full={days}\n",
            region = c.get("BACKUP_S3_REGION"),
            bucket = c.get("BACKUP_S3_BUCKET"),
            access = c.get("BACKUP_S3_ACCESS_KEY_ID"),
            secret = c.get("BACKUP_S3_SECRET_ACCESS_KEY"),
            prefix = c.get("BACKUP_S3_PREFIX"),
            days = c.get("BACKUP_S3_DAYS"),
        ));
        if !port.is_empty() {
            out.push_str(&format!("repo2-storage-port={port}\n"));
        }
    }
    out.push_str(&format!(
        "\n[{stanza}]\npg1-path={pg1_path}\npg1-socket-path=/var/run/postgresql\npg1-port={port}\n",
        stanza = crate::pgconf::STANZA,
        port = crate::pgconf::PORT,
    ));
    out
}

/// What restic's `snapshots --json` says about a snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Snapshot {
    pub id: String,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// The status of a finished run, as its manifest's tag says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    /// Every part was stored.
    Complete,
    /// Some parts failed; the manifest names them.
    Partial,
    /// The copy taken before a restore, an import or a delete.
    Safety,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Complete => "complete",
            RunStatus::Partial => "partial",
            RunStatus::Safety => "safety",
        }
    }

    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "complete" => Some(RunStatus::Complete),
            "partial" => Some(RunStatus::Partial),
            "safety" => Some(RunStatus::Safety),
            _ => None,
        }
    }
}

impl Snapshot {
    /// The run, from the first `run:` tag.
    pub fn run(&self) -> Option<&str> {
        self.tags.iter().find_map(|t| t.strip_prefix("run:"))
    }

    pub fn is_manifest(&self) -> bool {
        self.tags.iter().any(|t| t == "manifest")
    }

    pub fn status(&self) -> Option<RunStatus> {
        self.tags.iter().find_map(|t| RunStatus::from_tag(t))
    }

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }
}

/// A finished run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub run: String,
    /// `None` for a manifest without a status tag.
    pub status: Option<RunStatus>,
}

/// `list_runs`: the finished runs (those with a manifest), oldest first.
pub fn list_runs(snapshots: &[Snapshot]) -> Vec<Run> {
    let mut runs: Vec<Run> = snapshots
        .iter()
        .filter(|s| s.is_manifest())
        .filter_map(|s| {
            s.run().map(|r| Run {
                run: r.to_owned(),
                status: s.status(),
            })
        })
        .collect();
    runs.sort_by(|a, b| a.run.cmp(&b.run));
    runs
}

/// `latest_run`: the newest complete run, otherwise the newest partial one. Safety copies never count.
pub fn latest_run(runs: &[Run]) -> Option<&str> {
    let regular: Vec<&Run> = runs
        .iter()
        .filter(|r| r.status != Some(RunStatus::Safety))
        .collect();
    regular
        .iter()
        .rev()
        .find(|r| r.status == Some(RunStatus::Complete))
        .or_else(|| regular.last())
        .map(|r| r.run.as_str())
}

/// `snapshot_of`: the newest snapshot of `item` in a run.
pub fn snapshot_of<'a>(snapshots: &'a [Snapshot], run: &str, item: &str) -> Option<&'a str> {
    let tag = format!("run:{run}");
    let path = format!("/{item}");
    snapshots
        .iter()
        .filter(|s| s.has_tag(&tag) && s.paths.first().is_some_and(|p| *p == path))
        .max_by(|a, b| a.time.cmp(&b.time))
        .map(|s| s.id.as_str())
}

/// `check_owner`: how many manifests of another server a repository holds. Anything but 0 refuses the repository.
pub fn foreign_runs(snapshots: &[Snapshot], server_tag: &str) -> usize {
    snapshots
        .iter()
        .filter(|s| s.is_manifest() && !s.has_tag(server_tag))
        .count()
}

/// The time a run started, from its name: `20261203T020000Z`, with a suffix such as `-safety`.
pub fn run_time(run: &str) -> Option<DateTime<Utc>> {
    let head = run.get(..16)?;
    NaiveDateTime::parse_from_str(head, "%Y%m%dT%H%M%SZ")
        .ok()
        .map(|t| t.and_utc())
}

/// `begin_run`: the name of a run that starts now, and the time its snapshots carry.
pub fn run_name(now: DateTime<Utc>, suffix: &str) -> (String, String) {
    (
        format!("{}{suffix}", now.format("%Y%m%dT%H%M%SZ")),
        now.format("%Y-%m-%d %H:%M:%S").to_string(),
    )
}

/// Why the retention cannot decide.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the run {0} has no time in its name")]
pub struct BadRun(pub String);

/// `retention_drop_ids`: the snapshots of the runs that go. Whole runs are kept or removed, never single snapshots,
/// so a later run of the same day (a safety copy, a manual or a partial run) never takes part of another with it.
/// - the last 48 hours: every run;
/// - up to `days`: the newest complete run of each day (the newest partial one when the day has none);
/// - safety copies: `days`.
///
/// Days count from the newest backup, not from today: when backups stop working, nothing is removed any more.
pub fn retention_drop(snapshots: &[Snapshot], days: i64) -> Result<Vec<String>, BadRun> {
    struct Entry<'a> {
        id: &'a str,
        run: &'a str,
        manifest: bool,
        status: Option<RunStatus>,
        at: i64,
    }
    fn rank<'b>(x: &Entry<'b>) -> (bool, &'b str) {
        (x.status == Some(RunStatus::Complete), x.run)
    }
    let mut all = Vec::new();
    for s in snapshots {
        let Some(run) = s.run() else { continue };
        let at = run_time(run)
            .ok_or_else(|| BadRun(run.to_owned()))?
            .timestamp();
        all.push(Entry {
            id: &s.id,
            run,
            manifest: s.is_manifest(),
            status: s.status(),
            at,
        });
    }
    let regular: Vec<&Entry> = all
        .iter()
        .filter(|e| e.manifest && !e.run.ends_with("-safety"))
        .collect();
    let Some(newest) = regular.iter().map(|e| e.at).max() else {
        return Ok(Vec::new());
    };
    let window = days * DAY_SECONDS;
    let mut keep: BTreeSet<&str> = BTreeSet::new();
    // The newest run of each day in the window, complete ones first.
    let mut daily: std::collections::BTreeMap<&str, &Entry> = std::collections::BTreeMap::new();
    for e in &regular {
        let age = newest - e.at;
        if age <= RECENT_SECONDS {
            keep.insert(e.run);
        } else if age <= window {
            let day = e.run.get(..8).unwrap_or(e.run);
            let better = daily.get(day).is_none_or(|best| rank(e) > rank(best));
            if better {
                daily.insert(day, e);
            }
        }
    }
    keep.extend(daily.values().map(|e| e.run));
    for e in &all {
        let age = newest - e.at;
        if (e.manifest && e.run.ends_with("-safety") && age <= window) || age <= RECENT_SECONDS {
            keep.insert(e.run);
        }
    }
    Ok(all
        .iter()
        .filter(|e| !keep.contains(e.run))
        .map(|e| e.id.to_owned())
        .collect())
}

/// The prune option of the retention in S3: blocks that are only partly used are rewritten once a week (on Sunday),
/// because that costs traffic.
pub fn s3_max_unused(weekday_from_monday: u32) -> &'static str {
    if weekday_from_monday == 7 {
        "10%"
    } else {
        "unlimited"
    }
}

/// `free_space`'s choice: the run to remove next, safety copies first, then the oldest; `None` when only the newest
/// `keep` runs are left. `runs` are the distinct runs on this server, oldest first.
pub fn next_to_free(runs: &[String], keep: usize) -> Option<&str> {
    if let Some(safety) = runs.iter().find(|r| r.ends_with("-safety")) {
        return Some(safety);
    }
    if runs.len() <= keep {
        return None;
    }
    runs.first().map(String::as_str)
}

/// `excluded`: `name` matches a pattern of `BACKUP_EXCLUDE` (shell patterns, separated by spaces).
pub fn excluded(name: &str, patterns: &str) -> bool {
    patterns
        .split_whitespace()
        .any(|p| glob(p.as_bytes(), name.as_bytes()))
}

/// A shell pattern: `*`, `?`, and bracket expressions with ranges and `!` or `^`.
fn glob(p: &[u8], s: &[u8]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(b'*') => (0..=s.len()).any(|i| glob(&p[1..], &s[i..])),
        Some(b'?') => !s.is_empty() && glob(&p[1..], &s[1..]),
        Some(b'[') => {
            let Some(&c) = s.first() else { return false };
            match bracket(&p[1..], c) {
                Some((matched, rest)) => matched && glob(rest, &s[1..]),
                // An unclosed bracket is a plain character.
                None => c == b'[' && glob(&p[1..], &s[1..]),
            }
        }
        Some(&c) => s.first() == Some(&c) && glob(&p[1..], &s[1..]),
    }
}

/// Matches `c` against a bracket expression; returns whether it matched and the pattern after the `]`.
fn bracket(p: &[u8], c: u8) -> Option<(bool, &[u8])> {
    let (negate, mut i) = match p.first() {
        Some(b'!' | b'^') => (true, 1),
        _ => (false, 0),
    };
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        let x = p[i];
        if x == b']' && !first {
            return Some((matched != negate, &p[i + 1..]));
        }
        first = false;
        if i + 2 < p.len() && p[i + 1] == b'-' && p[i + 2] != b']' {
            if (x..=p[i + 2]).contains(&c) {
                matched = true;
            }
            i += 3;
        } else {
            if x == c {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

/// One part of a run, as its manifest lists it: `item`, `size` and `added` (bytes), and what the part is (`kind` and
/// the fields of that kind).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub item: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub added: u64,
    #[serde(flatten)]
    pub meta: Map<String, Value>,
}

impl Item {
    /// `add_item`: the part and restic's summary of storing it.
    pub fn new(item: &str, summary: &Value, meta: Map<String, Value>) -> Self {
        let n = |k: &str| summary.get(k).and_then(Value::as_u64);
        Item {
            item: item.to_owned(),
            size: n("total_bytes_processed").unwrap_or(0),
            added: n("data_added_packed")
                .or_else(|| n("data_added"))
                .unwrap_or(0),
            meta,
        }
    }

    pub fn kind(&self) -> &str {
        self.meta.get("kind").and_then(Value::as_str).unwrap_or("")
    }
}

/// The manifest of a run, format 3: the last snapshot of a run, which says what the run holds and what failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub run: String,
    pub status: RunStatus,
    pub host: String,
    /// Unix seconds.
    pub completed: i64,
    pub items: Vec<Item>,
    #[serde(default)]
    pub errors: Vec<String>,
}

pub const MANIFEST_FORMAT: u32 = 3;

/// `pitr_json`'s MySQL part: a run can be rolled forward while the binary logs since it are still on the server, so the
/// window starts with the oldest complete run younger than `MYSQL_BINLOG_EXPIRE_SECONDS` less an hour. `runs` are the
/// finished runs, oldest first.
pub fn mysql_pitr_from(
    runs: &[Run],
    now: DateTime<Utc>,
    binlog_expire_seconds: i64,
) -> Option<DateTime<Utc>> {
    let limit = now.timestamp() - binlog_expire_seconds + 3600;
    runs.iter()
        .filter(|r| r.status == Some(RunStatus::Complete))
        .filter(|r| is_plain_run(&r.run))
        .filter_map(|r| run_time(&r.run))
        .find(|t| t.timestamp() >= limit)
}

/// A run without a suffix: `20261203T020000Z`.
pub fn is_plain_run(run: &str) -> bool {
    run.len() == 16 && run_time(run).is_some()
}

/// A name a run can have: what `show`, `verify` and `restore --run` accept.
pub fn valid_run(run: &str) -> bool {
    run_time(run).is_some()
        && run
            .get(16..)
            .is_some_and(|rest| rest.is_empty() || rest == "-safety")
}

/// A size in bytes as `numfmt --to=iec` writes it: `512`, `1.5K`, `20M`, `3.1G`.
pub fn iec(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["K", "M", "G", "T", "P", "E"];
    if bytes < 1024 {
        return bytes.to_string();
    }
    let mut v = bytes as f64;
    let mut unit = "";
    for u in UNITS {
        if v < 1024.0 {
            break;
        }
        v /= 1024.0;
        unit = u;
    }
    // numfmt rounds up, and drops the decimal from 10 on.
    if v < 10.0 {
        let tenths = (v * 10.0).ceil() / 10.0;
        if tenths >= 10.0 {
            format!("10{unit}")
        } else {
            format!("{tenths:.1}{unit}")
        }
    } else {
        format!("{}{unit}", v.ceil() as u64)
    }
}

/// `PG_TIME_RE` and `_pg_valid_time`: `YYYY-MM-DD HH:MM:SS`, a real time (UTC).
pub fn valid_pg_time(s: &str) -> bool {
    NaiveDateTime::parse_from_str(s, PG_TIME_FORMAT)
        .is_ok_and(|t| t.format(PG_TIME_FORMAT).to_string() == s)
}

/// The format of every time a recovery takes and shows.
pub const PG_TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

/// Unix seconds as `YYYY-MM-DD HH:MM:SS` UTC (jq's `strftime`).
pub fn pg_time(unix: i64) -> String {
    DateTime::from_timestamp(unix, 0)
        .map(|t| t.format(PG_TIME_FORMAT).to_string())
        .unwrap_or_default()
}

/// A WAL segment name: 24 upper-case hex digits.
pub fn valid_wal(s: &str) -> bool {
    s.len() == 24
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

/// The share of the data `restic check` reads on this server: a seventh in each ISO week, so everything is read once
/// in seven weeks.
pub fn check_subset(iso_week: u32) -> String {
    format!("{}/7", iso_week % 7 + 1)
}

/// `pgbackrest info --output=json` for one repository: how many full backups it holds.
pub fn full_backups(info: &Value) -> usize {
    info.get(0)
        .and_then(|s| s.get("backup"))
        .and_then(Value::as_array)
        .map_or(0, |b| {
            b.iter()
                .filter(|x| x.get("type").and_then(Value::as_str) == Some("full"))
                .count()
        })
}

/// The recovery window of PostgreSQL in one repository, UTC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub repo: Repository,
    pub from: String,
    pub to: String,
}

/// `pg_pitr_window`'s reckoning. `info` is `pgbackrest info --output=json`; `repos` the repository numbers in use;
/// `wal` and `at` what the running server's archiver reports (empty without one); `ends` the upload time of the newest
/// segment in each archive, for when the server does not run.
///
/// `from` is the end of the oldest backup. `to` is the last WAL the server archived when the repository holds it, or
/// else the newer of the newest backup and the end of the archive. A repository without a backup has no window.
pub fn pg_window(
    info: &Value,
    repos: &[u8],
    wal: &str,
    at: &str,
    ends: &std::collections::BTreeMap<u8, String>,
) -> Vec<Window> {
    let empty = Value::Null;
    let s = info.get(0).unwrap_or(&empty);
    let key = |v: &Value| {
        v.get("database")
            .and_then(|d| d.get("repo-key"))
            .and_then(Value::as_u64)
    };
    let list = |name: &str| {
        s.get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let backups = list("backup");
    let archives = list("archive");
    let mut out = Vec::new();
    for &k in repos {
        let stops: Vec<i64> = backups
            .iter()
            .filter(|b| key(b) == Some(u64::from(k)))
            .filter(|b| !b.get("error").and_then(Value::as_bool).unwrap_or(false))
            .filter_map(|b| b.get("timestamp")?.get("stop")?.as_i64())
            .collect();
        let (Some(&oldest), Some(&newest)) = (stops.iter().min(), stops.iter().max()) else {
            continue;
        };
        let max = archives
            .iter()
            .filter(|a| key(a) == Some(u64::from(k)))
            .map(|a| {
                a.get("max")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            })
            .max()
            .unwrap_or_default();
        let from = pg_time(oldest);
        let newest = pg_time(newest);
        let to = if !at.is_empty() && !wal.is_empty() && max.as_str() >= wal {
            at.to_owned()
        } else {
            let end = ends.get(&k).cloned().unwrap_or_else(|| newest.clone());
            newest.max(end)
        };
        out.push(Window {
            repo: if k == 1 {
                Repository::Server
            } else {
                Repository::S3
            },
            to: from.clone().max(to),
            from,
        });
    }
    out
}

/// `_pg_archive_end`, step 1: the newest database id (`VERSION-N`) in `repo-ls archive/main`.
pub fn archive_id(listing: &Value) -> Option<String> {
    listing
        .as_object()?
        .iter()
        .filter(|(_, v)| v.get("type").and_then(Value::as_str) == Some("path"))
        .filter_map(|(k, _)| {
            let (version, n) = k.split_once('-')?;
            (!version.is_empty() && version.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
            n.parse::<u64>().ok().map(|n| (n, k))
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, k)| k.clone())
}

/// Step 2: the newest timeline and log directory (16 hex digits).
pub fn timeline_dir(listing: &Value) -> Option<String> {
    listing
        .as_object()?
        .keys()
        .filter(|k| {
            k.len() == 16
                && k.bytes()
                    .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
        })
        .max()
        .cloned()
}

/// Step 3: the upload time of the newest segment, less a second.
pub fn segment_end(listing: &Value) -> Option<String> {
    listing
        .as_object()?
        .iter()
        .filter(|(k, _)| k.get(..24).is_some_and(valid_wal) && k.as_bytes().get(24) == Some(&b'-'))
        .max_by(|a, b| a.0.cmp(b.0))
        .and_then(|(_, v)| v.get("time")?.as_i64())
        .map(|t| pg_time(t - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, HostEnv, HostFacts};

    fn snap(id: &str, run: &str, manifest: Option<&str>) -> Snapshot {
        let mut tags = vec![format!("run:{run}"), "server:abc".to_owned()];
        if let Some(status) = manifest {
            tags.push("manifest".to_owned());
            tags.push(status.to_owned());
        }
        Snapshot {
            id: id.to_owned(),
            time: run.to_owned(),
            paths: vec![if manifest.is_some() {
                "/manifest.json".into()
            } else {
                "/files".into()
            }],
            tags,
        }
    }

    fn config(pairs: &[(&str, &str)]) -> Config {
        let text: String = pairs.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(&text).unwrap(), &facts)
    }

    #[test]
    fn runs_are_listed_oldest_first_and_the_latest_prefers_a_complete_one() {
        let s = vec![
            snap("a", "20261201T020000Z", Some("complete")),
            snap("b", "20261203T020000Z", Some("partial")),
            snap("c", "20261202T020000Z", Some("complete")),
            snap("d", "20261203T090000Z-safety", Some("safety")),
            snap("e", "20261203T030000Z", None),
        ];
        let runs = list_runs(&s);
        assert_eq!(
            runs.iter().map(|r| r.run.as_str()).collect::<Vec<_>>(),
            [
                "20261201T020000Z",
                "20261202T020000Z",
                "20261203T020000Z",
                "20261203T090000Z-safety"
            ]
        );
        assert_eq!(latest_run(&runs), Some("20261202T020000Z"));
        let partial_only = list_runs(&[snap("b", "20261203T020000Z", Some("partial"))]);
        assert_eq!(latest_run(&partial_only), Some("20261203T020000Z"));
        assert_eq!(
            latest_run(&list_runs(&[snap(
                "d",
                "20261203T090000Z-safety",
                Some("safety")
            )])),
            None
        );
    }

    #[test]
    fn a_snapshot_is_found_by_run_and_item_and_another_servers_runs_are_counted() {
        let mut s = vec![
            snap("a", "20261201T020000Z", None),
            snap("m", "20261201T020000Z", Some("complete")),
        ];
        s[0].paths = vec!["/managed-mysql/full".into()];
        assert_eq!(
            snapshot_of(&s, "20261201T020000Z", "managed-mysql/full"),
            Some("a")
        );
        assert_eq!(
            snapshot_of(&s, "20261201T020000Z", "manifest.json"),
            Some("m")
        );
        assert_eq!(snapshot_of(&s, "20261202T020000Z", "manifest.json"), None);
        assert_eq!(foreign_runs(&s, "server:abc"), 0);
        assert_eq!(foreign_runs(&s, "server:other"), 1);
    }

    #[test]
    fn retention_keeps_two_days_then_one_run_a_day_and_safety_copies_for_the_days() {
        let mut s = Vec::new();
        // The newest: 2026-12-20 02:00.
        for (id, run, status) in [
            ("n1", "20261220T020000Z", "complete"),
            ("n2", "20261219T020000Z", "partial"),
            ("n3", "20261218T030000Z", "complete"), // exactly 47 hours: kept
            // older than two days: one per day, complete first, the newest of them
            ("d1", "20261217T020000Z", "complete"),
            ("d2", "20261217T140000Z", "complete"),
            ("d3", "20261217T200000Z", "partial"),
            ("p1", "20261216T020000Z", "partial"),
            ("p2", "20261216T030000Z", "partial"),
            // beyond 3 days
            ("o1", "20261215T020000Z", "complete"),
            ("s1", "20261216T120000Z-safety", "safety"),
            ("s2", "20261210T120000Z-safety", "safety"),
        ] {
            s.push(snap(id, run, Some(status)));
            s.push(snap(&format!("{id}-files"), run, None));
        }
        // A run without its manifest yet, younger than two days: kept with all its parts.
        s.push(snap("w1", "20261220T030000Z", None));
        let drop: BTreeSet<String> = retention_drop(&s, 4).unwrap().into_iter().collect();
        let expect: BTreeSet<String> = ["d1", "d3", "p1", "o1", "s2"]
            .iter()
            .flat_map(|id| [id.to_string(), format!("{id}-files")])
            .collect();
        assert_eq!(drop, expect);
    }

    #[test]
    fn retention_removes_nothing_without_a_regular_run_and_refuses_a_run_without_time() {
        assert!(
            retention_drop(&[snap("s", "20261210T120000Z-safety", Some("safety"))], 1)
                .unwrap()
                .is_empty()
        );
        assert!(retention_drop(&[snap("x", "garbage", Some("complete"))], 1).is_err());
        assert!(retention_drop(&[], 7).unwrap().is_empty());
    }

    #[test]
    fn free_space_removes_safety_copies_first_then_the_oldest_but_keeps_the_newest() {
        let runs: Vec<String> = [
            "20261201T020000Z",
            "20261202T020000Z-safety",
            "20261203T020000Z",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(next_to_free(&runs, 3), Some("20261202T020000Z-safety"));
        let plain = vec![runs[0].clone(), runs[2].clone()];
        assert_eq!(next_to_free(&plain, 1), Some("20261201T020000Z"));
        assert_eq!(next_to_free(&plain, 3), None);
    }

    #[test]
    fn exclusion_patterns_are_shell_patterns() {
        assert!(excluded("tmp_cache", "logs tmp_*"));
        assert!(excluded("a1", "a?"));
        assert!(excluded("x7", "x[0-9]"));
        assert!(!excluded("xa", "x[0-9]"));
        assert!(excluded("xa", "x[!0-9]"));
        assert!(!excluded("shop", "sho shopx"));
        assert!(!excluded("shop", ""));
        assert!(excluded("[a", "[a"));
    }

    #[test]
    fn repositories_follow_the_targets() {
        let local = config(&[("BACKUP_LOCAL_ENABLED", "true")]);
        let s3 = config(&[("BACKUP_S3_ENABLED", "true")]);
        let both = config(&[
            ("BACKUP_LOCAL_ENABLED", "true"),
            ("BACKUP_S3_ENABLED", "true"),
        ]);
        let off = config(&[]);
        assert_eq!(primary(&local), Repository::Server);
        assert_eq!(primary(&s3), Repository::S3);
        assert_eq!(primary(&both), Repository::Server);
        assert_eq!(primary(&off), Repository::Server);
        assert_eq!(
            repositories(&both, false),
            [Repository::S3, Repository::Server]
        );
        assert_eq!(repositories(&off, true), [Repository::Server]);
        assert!(repositories(&off, false).is_empty());
        assert_eq!(pgbackrest_repos(&both), [1, 2]);
        assert_eq!(preferred(&both), Repository::S3);
        assert_eq!(local_dir(&local), "/var/backups/coolify-dbhost/restic");
    }

    #[test]
    fn pgbackrest_has_a_repository_for_each_target() {
        let c = config(&[
            ("BACKUP_LOCAL_ENABLED", "true"),
            ("BACKUP_S3_ENABLED", "true"),
            ("BACKUP_SERVER_DAYS", "7"),
            ("BACKUP_S3_BUCKET", "bucket"),
            ("BACKUP_S3_ACCESS_KEY_ID", "AKID"),
            ("BACKUP_S3_SECRET_ACCESS_KEY", "SECRET"),
            ("BACKUP_S3_ENDPOINT", "https://s3.example.com:9000"),
        ]);
        let conf = pgbackrest_conf(
            &c,
            Some(&"k".repeat(64)),
            150,
            "/var/lib/postgresql/18/docker",
        );
        assert!(conf.contains("archive-push-queue-max=7GB\n"));
        assert!(conf.contains(&format!("repo1-path=/var/lib/pgbackrest\nrepo1-bundle=y\nrepo1-block=y\nrepo1-cipher-type=aes-256-cbc\nrepo1-cipher-pass={}\nrepo1-retention-full-type=time\nrepo1-retention-full=7\n", "k".repeat(64))));
        assert!(conf.contains("repo2-s3-endpoint=s3.example.com\n"));
        assert!(conf.contains("repo2-s3-key-secret=SECRET\n"));
        assert!(conf.contains("repo2-path=/database-backups/pgbackrest\n"));
        assert!(conf.contains("repo2-retention-full=49\nrepo2-storage-port=9000\n"));
        assert!(conf.ends_with("\n[main]\npg1-path=/var/lib/postgresql/18/docker\npg1-socket-path=/var/run/postgresql\npg1-port=5432\n"));
        let off = pgbackrest_conf(&config(&[]), None, 1000, "/x");
        assert!(!off.contains("repo1") && !off.contains("repo2"));
        assert!(off.contains("archive-push-queue-max=16GB\n"));
        assert_eq!(archive_queue_max_gb(10), 1);
    }

    #[test]
    fn the_postgresql_window_follows_the_backups_and_the_archive() {
        use std::collections::BTreeMap;
        let info = serde_json::json!([{
            "backup": [
                {"type": "full", "database": {"repo-key": 1}, "timestamp": {"stop": 1_764_727_200}},
                {"type": "diff", "database": {"repo-key": 1}, "timestamp": {"stop": 1_764_813_600}},
                {"type": "full", "database": {"repo-key": 1}, "timestamp": {"stop": 1_764_640_800}, "error": true},
                {"type": "full", "database": {"repo-key": 2}, "timestamp": {"stop": 1_764_813_600}}
            ],
            "archive": [
                {"database": {"repo-key": 1}, "max": "000000010000000000000009"},
                {"database": {"repo-key": 2}, "max": "000000010000000000000005"}
            ]
        }]);
        assert_eq!(full_backups(&info), 3);
        let w = pg_window(
            &info,
            &[1, 2],
            "000000010000000000000009",
            "2025-12-04 10:00:00",
            &BTreeMap::new(),
        );
        assert_eq!(
            w,
            [
                Window {
                    repo: Repository::Server,
                    from: "2025-12-03 02:00:00".into(),
                    to: "2025-12-04 10:00:00".into()
                },
                // S3 has not received the last segment: its window ends with its newest backup.
                Window {
                    repo: Repository::S3,
                    from: "2025-12-04 02:00:00".into(),
                    to: "2025-12-04 02:00:00".into()
                },
            ]
        );
        // Without a running server: the end of each archive.
        let ends = BTreeMap::from([(2, "2025-12-04 08:00:00".to_owned())]);
        let w = pg_window(&info, &[1, 2], "", "", &ends);
        assert_eq!(w[0].to, "2025-12-04 02:00:00");
        assert_eq!(w[1].to, "2025-12-04 08:00:00");
        assert!(pg_window(&serde_json::json!([]), &[1], "", "", &BTreeMap::new()).is_empty());
        assert!(pg_window(&info, &[], "", "", &BTreeMap::new()).is_empty());
    }

    #[test]
    fn the_end_of_the_archive_is_found_in_three_listings() {
        let ids = serde_json::json!({"18-1": {"type": "path"}, "18-2": {"type": "path"}, "17-10": {"type": "file"}, "x-3": {"type": "path"}});
        assert_eq!(archive_id(&ids).as_deref(), Some("18-2"));
        let dirs =
            serde_json::json!({"0000000100000000": {}, "0000000200000001": {}, "archive.info": {}});
        assert_eq!(timeline_dir(&dirs).as_deref(), Some("0000000200000001"));
        let files = serde_json::json!({
            "000000020000000100000003-abc.zst": {"time": 1_764_813_601},
            "000000020000000100000002-def.zst": {"time": 1_764_900_000},
            "000000020000000100000004.partial": {"time": 1}
        });
        assert_eq!(segment_end(&files).as_deref(), Some("2025-12-04 02:00:00"));
        assert_eq!(segment_end(&serde_json::json!({})), None);
    }

    #[test]
    fn times_and_wal_names() {
        assert!(valid_pg_time("2026-12-03 02:00:00"));
        assert!(!valid_pg_time("2026-02-30 02:00:00"));
        assert!(!valid_pg_time("2026-12-03T02:00:00"));
        assert!(!valid_pg_time("2026-12-03 2:00:00"));
        assert_eq!(pg_time(0), "1970-01-01 00:00:00");
        assert!(valid_wal("000000010000000000000009"));
        assert!(!valid_wal("00000001000000000000000g"));
        assert_eq!(check_subset(49), "1/7");
        assert_eq!(check_subset(1), "2/7");
    }

    #[test]
    fn keys_runs_and_sizes() {
        assert!(valid_key(&"ab12".repeat(16)));
        assert!(!valid_key("short"));
        assert!(!valid_key(&format!("{} x", "a".repeat(40))));
        assert!(valid_run("20261203T020000Z"));
        assert!(valid_run("20261203T020000Z-safety"));
        assert!(!valid_run("20261203T020000Z-x"));
        assert!(!valid_run("latest"));
        let now = run_time("20261203T120000Z").unwrap();
        assert_eq!(run_name(now, "-safety").0, "20261203T120000Z-safety");
        assert_eq!(run_name(now, "").1, "2026-12-03 12:00:00");
        assert_eq!(iec(512), "512");
        assert_eq!(iec(1536), "1.5K");
        assert_eq!(iec(20 * 1024 * 1024), "20M");
        assert_eq!(iec(10 * 1024 * 1024 + 1), "11M");
    }

    #[test]
    fn the_mysql_window_starts_with_the_oldest_complete_run_whose_binary_logs_remain() {
        let runs = list_runs(&[
            snap("a", "20261128T020000Z", Some("complete")),
            snap("b", "20261201T020000Z", Some("partial")),
            snap("c", "20261202T020000Z", Some("complete")),
            snap("d", "20261203T020000Z", Some("complete")),
        ]);
        let now = run_time("20261203T120000Z").unwrap();
        // Three days of binary logs, less an hour: from 2026-11-30 13:00.
        assert_eq!(
            mysql_pitr_from(&runs, now, 259_200),
            run_time("20261202T020000Z")
        );
        assert_eq!(mysql_pitr_from(&runs, now, 3600), None);
    }

    #[test]
    fn an_item_takes_its_sizes_from_the_restic_summary() {
        let mut meta = Map::new();
        meta.insert("kind".into(), Value::from("redis"));
        let item = Item::new(
            "redis/shop",
            &serde_json::json!({"message_type": "summary", "total_bytes_processed": 4096, "data_added": 100, "data_added_packed": 60}),
            meta,
        );
        assert_eq!((item.size, item.added, item.kind()), (4096, 60, "redis"));
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"item": "redis/shop", "size": 4096, "added": 60, "kind": "redis"})
        );
        let m: Manifest = serde_json::from_value(serde_json::json!({
            "format": 3, "run": "20261203T020000Z", "status": "partial", "host": "db", "completed": 1,
            "items": [json], "errors": ["redis/crm"]
        }))
        .unwrap();
        assert_eq!(m.status, RunStatus::Partial);
        assert_eq!(m.items[0].item, "redis/shop");
    }
}
