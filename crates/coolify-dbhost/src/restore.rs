//! Restores, exports and imports (database-deployer's `bin/db-restore.sh` and the export and import of
//! `bin/db-project.sh`): what a restore may ask for, the confirmation it needs, the filters a dump passes through, the
//! roles a PostgreSQL backup may bring back, and the names of export files. The agent runs them on the host and
//! coolify-rs checks a request with them before it sends it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use chrono::{DateTime, NaiveDateTime, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::backup::{
    PG_TIME_FORMAT, Repository, Run, RunStatus, is_plain_run, latest_run, run_time, valid_pg_time,
    valid_run,
};
use crate::config::valid_project_name;

/// Where `database_export` writes its files, root only (`DD_EXPORTS`). The maintenance window removes them after
/// [`EXPORT_DAYS`].
pub const EXPORTS_DIR: &str = "/var/lib/coolify-dbhost/exports";

/// Where coolify-rs puts an uploaded dump for `database_import`, root only. The import removes it, however it ends.
pub const IMPORTS_DIR: &str = "/var/lib/coolify-dbhost/imports";

/// MySQL's schemas that no restore and no import may touch.
pub const MYSQL_SYSTEM: &[&str] = &[
    "mysql",
    "sys",
    "information_schema",
    "performance_schema",
    "managed",
];

/// PostgreSQL's databases that no restore and no import may touch.
pub const PG_SYSTEM: &[&str] = &["postgres", "template0", "template1"];

/// What to type to restore every MySQL database of a backup.
pub const CONFIRM_MYSQL_SERVER: &str = "RESTORE ALL";
/// ... the whole PostgreSQL server.
pub const CONFIRM_POSTGRESQL_SERVER: &str = "RESTORE POSTGRESQL";
/// ... every part of a backup.
pub const CONFIRM_EVERYTHING: &str = "EVERYTHING";

static MYSQL_DATABASE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap_or_else(|_| unreachable!()));
static PG_DATABASE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]{0,62}$").unwrap_or_else(|_| unreachable!()));
static MYSQL_OPTIONS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^CHARACTER SET [a-z0-9]+ COLLATE [a-z0-9_]+$").unwrap_or_else(|_| unreachable!())
});
static PG_OPTIONS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(ENCODING '[A-Za-z0-9_]+'( [A-Z_]+ '[A-Za-z0-9_.@-]*')*)?$")
        .unwrap_or_else(|_| unreachable!())
});

/// A database name a MySQL restore or import takes: not a system schema, and not one a client would read as an option.
pub fn valid_mysql_database(name: &str) -> bool {
    MYSQL_DATABASE.is_match(name) && !name.starts_with('-') && !MYSQL_SYSTEM.contains(&name)
}

/// A database name a PostgreSQL restore or import takes: not a system database, not the item of the roles.
pub fn valid_pg_database(name: &str) -> bool {
    PG_DATABASE.is_match(name) && !PG_SYSTEM.contains(&name) && name != "globals"
}

/// The character set and collation of a MySQL database as the manifest keeps them.
pub fn valid_mysql_options(options: &str) -> bool {
    MYSQL_OPTIONS.is_match(options)
}

/// Encoding and locale of a PostgreSQL database as the manifest keeps them; anything else is dropped.
pub fn valid_pg_options(options: &str) -> bool {
    PG_OPTIONS.is_match(options)
}

// -------------------------------------------------------------------------------------------------------------------
// What a restore asks for

/// The part of a backup a restore brings back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// `managed-mysql`: every MySQL database of the backup; the others stay.
    MysqlServer,
    /// `managed-mysql/DATABASE`.
    MysqlDatabase(String),
    /// `managed-postgresql`: the whole server, from its physical backups and the WAL archive.
    PostgresqlServer,
    /// `managed-postgresql/DATABASE`.
    PostgresqlDatabase(String),
    /// `redis/PROJECT`.
    Redis(String),
    /// `--everything`: every database and every Redis of the backup.
    Everything,
}

impl Part {
    /// `managed-mysql/shop`, `redis/shop`, ...: the item of a backup, as `backup show` lists it.
    pub fn parse(item: &str) -> Result<Self, String> {
        Ok(match item {
            "everything" => Part::Everything,
            "managed-mysql" | "managed-mysql/full" => Part::MysqlServer,
            "managed-postgresql" => Part::PostgresqlServer,
            _ => {
                if let Some(db) = item.strip_prefix("managed-mysql/") {
                    if !valid_mysql_database(db) {
                        return Err(format!("{db} is not a database a restore can replace."));
                    }
                    Part::MysqlDatabase(db.to_owned())
                } else if let Some(db) = item.strip_prefix("managed-postgresql/") {
                    if !valid_pg_database(db) {
                        return Err(format!("{db} is not a database a restore can replace."));
                    }
                    Part::PostgresqlDatabase(db.to_owned())
                } else if let Some(name) = item.strip_prefix("redis/") {
                    if !valid_project_name(name) {
                        return Err(format!("{name} is not a project name."));
                    }
                    Part::Redis(name.to_owned())
                } else {
                    return Err(format!("{item} is not a part of a backup."));
                }
            }
        })
    }

    /// The item, as a backup's manifest names it.
    pub fn item(&self) -> String {
        match self {
            Part::MysqlServer => "managed-mysql".into(),
            Part::MysqlDatabase(db) => format!("managed-mysql/{db}"),
            Part::PostgresqlServer => "managed-postgresql".into(),
            Part::PostgresqlDatabase(db) => format!("managed-postgresql/{db}"),
            Part::Redis(name) => format!("redis/{name}"),
            Part::Everything => "everything".into(),
        }
    }

    /// The engine, for the log's component and the settings it needs.
    pub fn engine(&self) -> Option<&'static str> {
        match self {
            Part::MysqlServer | Part::MysqlDatabase(_) => Some("mysql"),
            Part::PostgresqlServer | Part::PostgresqlDatabase(_) => Some("postgresql"),
            Part::Redis(_) => Some("redis"),
            Part::Everything => None,
        }
    }
}

/// The moment a restore rolls forward to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Until {
    /// `YYYY-MM-DD HH:MM:SS`, UTC.
    Time(String),
    /// The newest state the backups hold; the whole PostgreSQL server only.
    Latest,
}

impl Until {
    pub fn as_str(&self) -> &str {
        match self {
            Until::Time(t) => t,
            Until::Latest => "latest",
        }
    }

    /// The time as Unix seconds; `None` for `latest`.
    pub fn epoch(&self) -> Option<i64> {
        match self {
            Until::Time(t) => NaiveDateTime::parse_from_str(t, PG_TIME_FORMAT)
                .ok()
                .map(|t| t.and_utc().timestamp()),
            Until::Latest => None,
        }
    }
}

/// A restore, as `restore` takes it: the part, the backup (`run` from the repository `from`, else the newest), a new
/// name (`as`), a point in time (`until`) and, for the whole MySQL server, the accounts of the projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub part: Part,
    pub run: Option<String>,
    pub from: Option<Repository>,
    pub target: Option<String>,
    pub until: Option<Until>,
    pub with_accounts: bool,
}

/// A refused restore: the field and the message the form shows beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub field: &'static str,
    pub message: String,
}

fn refuse(field: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        field,
        message: message.into(),
    }
}

fn opt_str<'a>(
    args: &'a Map<String, Value>,
    key: &'static str,
) -> Result<Option<&'a str>, Refusal> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(refuse(key, format!("{key} must be text."))),
    }
}

impl Spec {
    /// A restore of a part with nothing else chosen: the newest backup, in place.
    pub fn of(part: Part) -> Self {
        Spec {
            part,
            run: None,
            from: None,
            target: None,
            until: None,
            with_accounts: false,
        }
    }

    /// The request's arguments, with the preconditions `db-restore` itself has: MySQL to a point in time needs one
    /// database; `as` is for one database, with a name of its own; Redis has no point in time; `with_accounts` goes
    /// with the whole MySQL server only. A request from coolify-rs also passes [`Spec::check_request`].
    pub fn from_args(args: &Map<String, Value>, now: DateTime<Utc>) -> Result<Self, Refusal> {
        let item =
            opt_str(args, "item")?.ok_or_else(|| refuse("item", "Choose what to restore."))?;
        let part = Part::parse(item).map_err(|m| refuse("item", m))?;
        let run = match opt_str(args, "run")? {
            None | Some("latest") => None,
            Some(r) if valid_run(r) => Some(r.to_owned()),
            Some(_) => return Err(refuse("run", "That is not a backup.")),
        };
        let from = match opt_str(args, "from")? {
            None => None,
            Some(f) => Some(
                Repository::parse(f)
                    .ok_or_else(|| refuse("from", "A backup is on this server or in S3."))?,
            ),
        };
        let target = opt_str(args, "as")?.map(str::to_owned);
        let until = match opt_str(args, "until")? {
            None => None,
            Some("latest") => Some(Until::Latest),
            Some(t) if valid_pg_time(t) => Some(Until::Time(t.to_owned())),
            Some(_) => {
                return Err(refuse(
                    "until",
                    "Give the point in time as YYYY-MM-DD HH:MM:SS, in UTC.",
                ));
            }
        };
        let with_accounts = match args.get("with_accounts") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(refuse("with_accounts", "with_accounts is true or false.")),
        };
        let spec = Spec {
            part,
            run,
            from,
            target,
            until,
            with_accounts,
        };
        spec.check(now)?;
        Ok(spec)
    }

    /// The rules a restore that coolify-rs asks for has on top of [`Spec::check`], as database-deployer's
    /// `console-runner.py` has them (ADR 0016, section 6.2): a backup is named with the place it is stored; without a
    /// backup, a point in time chooses the repository itself; and one of the two is chosen. The command line has none
    /// of them: it takes the newest backup, from wherever it is.
    pub fn check_request(&self) -> Result<(), Refusal> {
        if self.run.is_some() && self.from.is_none() {
            return Err(refuse(
                "from",
                "Say where the backup is stored: on this server or in S3.",
            ));
        }
        if self.run.is_none() && self.until.is_none() {
            return Err(refuse("run", "Choose a backup or a point in time."));
        }
        if self.run.is_none() && self.from.is_some() {
            return Err(refuse(
                "from",
                "A point in time without a backup chooses the repository itself.",
            ));
        }
        Ok(())
    }

    /// The rules between the fields, for a spec from a request or from the command line.
    pub fn check(&self, now: DateTime<Utc>) -> Result<(), Refusal> {
        let single = matches!(
            self.part,
            Part::MysqlDatabase(_) | Part::PostgresqlDatabase(_)
        );
        if let Some(t) = &self.target {
            if !single {
                return Err(refuse("as", "A new name is for one database only."));
            }
            let ok = match &self.part {
                Part::MysqlDatabase(_) => valid_mysql_database(t),
                _ => valid_pg_database(t),
            };
            if !ok {
                return Err(refuse(
                    "as",
                    format!("{t} is not a name the new database can have."),
                ));
            }
            if Some(t.as_str()) == self.database() {
                return Err(refuse(
                    "as",
                    "The copy needs a name of its own; without one, the database is replaced.",
                ));
            }
        }
        if self.with_accounts && self.part != Part::MysqlServer {
            return Err(refuse(
                "with_accounts",
                "The accounts of the projects come back with every MySQL database only.",
            ));
        }
        match (&self.part, &self.until) {
            (Part::PostgresqlServer, None) => {
                return Err(refuse(
                    "until",
                    "The whole PostgreSQL server restores from its physical backups: choose a point in time or the newest state.",
                ));
            }
            (Part::PostgresqlServer, Some(_)) if self.run.is_some() => {
                return Err(refuse(
                    "run",
                    "The whole PostgreSQL server restores from its physical backups, not from one backup.",
                ));
            }
            (Part::PostgresqlDatabase(_), Some(_)) if self.run.is_some() => {
                return Err(refuse(
                    "run",
                    "A point in time of PostgreSQL comes from the WAL archive: choose the time, not a backup.",
                ));
            }
            (Part::Redis(_), Some(_)) => {
                return Err(refuse("until", "Redis has no point in time."));
            }
            (Part::MysqlServer | Part::Everything, Some(_)) => {
                return Err(refuse(
                    "until",
                    "MySQL rolls forward one database at a time.",
                ));
            }
            (Part::MysqlDatabase(_) | Part::PostgresqlDatabase(_), Some(Until::Latest)) => {
                return Err(refuse(
                    "until",
                    "The newest state is for the whole PostgreSQL server; give a time.",
                ));
            }
            _ => {}
        }
        if let Some(until) = self.until.as_ref().and_then(Until::epoch) {
            if until > now.timestamp() {
                return Err(refuse("until", "The point in time is in the future."));
            }
            if let (Part::MysqlDatabase(_), Some(run)) = (&self.part, &self.run) {
                if !is_plain_run(run) {
                    return Err(refuse(
                        "run",
                        "A point in time starts from a regular backup, not a safety copy.",
                    ));
                }
                if run_time(run).is_some_and(|t| t.timestamp() >= until) {
                    return Err(refuse(
                        "until",
                        "The point in time is before the backup; choose an older backup.",
                    ));
                }
            }
        }
        Ok(())
    }

    /// The database of a single-database restore.
    pub fn database(&self) -> Option<&str> {
        match &self.part {
            Part::MysqlDatabase(db) | Part::PostgresqlDatabase(db) => Some(db),
            _ => None,
        }
    }

    /// The database that is written: the new name, else the database itself.
    pub fn written(&self) -> Option<&str> {
        self.target.as_deref().or(self.database())
    }

    /// What the user types to confirm (`confirm_exact`): the database or project, or a phrase for a whole server.
    pub fn confirmation(&self) -> String {
        match &self.part {
            Part::MysqlServer => CONFIRM_MYSQL_SERVER.into(),
            Part::PostgresqlServer => CONFIRM_POSTGRESQL_SERVER.into(),
            Part::Everything => CONFIRM_EVERYTHING.into(),
            Part::Redis(name) => name.clone(),
            Part::MysqlDatabase(_) | Part::PostgresqlDatabase(_) => {
                self.written().unwrap_or_default().to_owned()
            }
        }
    }

    /// The request's arguments for this spec.
    pub fn args(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("item".into(), Value::String(self.part.item()));
        if let Some(run) = &self.run {
            m.insert("run".into(), Value::String(run.clone()));
        }
        if let Some(from) = self.from {
            m.insert("from".into(), Value::String(from.as_str().into()));
        }
        if let Some(t) = &self.target {
            m.insert("as".into(), Value::String(t.clone()));
        }
        if let Some(u) = &self.until {
            m.insert("until".into(), Value::String(u.as_str().into()));
        }
        if self.with_accounts {
            m.insert("with_accounts".into(), Value::Bool(true));
        }
        m
    }
}

/// A safety copy a restore or an import took, and how it comes back: the result of the job, which the UI turns into
/// "Restore Safety Copy".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Undo {
    pub item: String,
    pub run: String,
    pub from: Repository,
}

impl Undo {
    pub fn spec(&self) -> Result<Spec, String> {
        Ok(Spec {
            part: Part::parse(&self.item)?,
            run: Some(self.run.clone()),
            from: Some(self.from),
            target: None,
            until: None,
            with_accounts: false,
        })
    }
}

/// `select_run`: the backup of a restore within one repository's runs. A point in time without a run starts from the
/// newest complete regular backup before it; no run is the newest (`latest_run`); a named run must exist.
pub fn select_run(runs: &[Run], selected: Option<&str>, until: Option<i64>) -> Option<String> {
    match (selected, until) {
        (Some(run), _) => runs.iter().find(|r| r.run == run).map(|r| r.run.clone()),
        (None, Some(t)) => runs
            .iter()
            .filter(|r| r.status == Some(RunStatus::Complete) && is_plain_run(&r.run))
            .filter(|r| run_time(&r.run).is_some_and(|rt| rt.timestamp() < t))
            .map(|r| r.run.clone())
            .max(),
        (None, None) => latest_run(runs).map(str::to_owned),
    }
}

// -------------------------------------------------------------------------------------------------------------------
// The review before a restore

/// What the Restore page shows before the confirmation: what changes, the safety copy, how long it may take, how to
/// undo it, and what to type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Review {
    pub changes: String,
    pub safety: String,
    pub duration: String,
    pub undo: String,
    pub confirm: String,
}

/// How long loading `bytes` of a dump may take: MySQL loads in one thread, PostgreSQL and Redis faster.
pub fn estimate(part: &Part, bytes: Option<u64>) -> String {
    let rate: u64 = match part {
        Part::MysqlServer | Part::MysqlDatabase(_) | Part::Everything => 12,
        Part::PostgresqlDatabase(_) => 30,
        Part::Redis(_) => 60,
        Part::PostgresqlServer => {
            return "It depends on the size of the server and the changes to replay: minutes for a small server, hours for a large one.".into();
        }
    };
    let Some(bytes) = bytes else {
        return "It depends on the size of the backup.".into();
    };
    let secs = bytes / (rate * 1024 * 1024);
    if secs < 60 {
        "Less than a minute.".into()
    } else if secs < 3600 {
        let m = secs.div_ceil(60);
        format!("About {m} minute{}.", if m == 1 { "" } else { "s" })
    } else {
        let h = secs.div_ceil(3600);
        format!("About {h} hour{}.", if h == 1 { "" } else { "s" })
    }
}

/// A part a restore can take from one backup: [`Part::item`], and its size when the manifest says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restorable {
    pub item: String,
    /// The part of the manifest it comes from: every MySQL database is in `managed-mysql/full`.
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// What a restore can take from a backup, from its manifest's items: every MySQL database together and each one of
/// the full dump, each PostgreSQL database, each Redis, and everything. The configuration (`files`), the MySQL
/// accounts and the PostgreSQL roles come back with the parts they belong to, never on their own.
pub fn restorable(items: &[Value]) -> Vec<Restorable> {
    let mut out = Vec::new();
    let mut total = 0u64;
    for i in items {
        let Some(name) = i.get("item").and_then(Value::as_str) else {
            continue;
        };
        let size = i.get("size").and_then(Value::as_u64);
        if name == "managed-mysql/full" {
            total += size.unwrap_or(0);
            out.push(Restorable {
                item: "managed-mysql".to_owned(),
                source: name.to_owned(),
                size,
            });
            if let Some(dbs) = i.get("databases").and_then(Value::as_object) {
                let mut names: Vec<&String> =
                    dbs.keys().filter(|db| valid_mysql_database(db)).collect();
                names.sort();
                out.extend(names.into_iter().map(|db| Restorable {
                    item: format!("managed-mysql/{db}"),
                    source: name.to_owned(),
                    size: None,
                }));
            }
        } else if (name.starts_with("managed-postgresql/") || name.starts_with("redis/"))
            && Part::parse(name).is_ok()
        {
            total += size.unwrap_or(0);
            out.push(Restorable {
                item: name.to_owned(),
                source: name.to_owned(),
                size,
            });
        }
    }
    if !out.is_empty() {
        out.push(Restorable {
            item: "everything".to_owned(),
            source: String::new(),
            size: Some(total),
        });
    }
    out
}

/// The review of `spec`. `exists` says whether the database or Redis it writes is there now; `bytes` is the size of
/// the part in the backup, if known.
pub fn review(spec: &Spec, exists: bool, bytes: Option<u64>) -> Review {
    let state = match (&spec.until, &spec.run) {
        (Some(Until::Latest), _) => "the newest state of the backups".to_owned(),
        (Some(Until::Time(t)), _) => format!("its state at {t} UTC"),
        (None, Some(run)) => format!("the backup {run}"),
        (None, None) => "the newest backup".to_owned(),
    };
    let maintenance = " Put the application into maintenance mode first.";
    let with_safety = "A safety copy of the present state is stored first, as a backup of its own. If it cannot be made, nothing changes.";
    let restore_safety = "\"Restore Safety Copy\" on the result puts the present state back.";
    let mut duration = estimate(&spec.part, bytes);
    if matches!(spec.part, Part::MysqlDatabase(_)) && spec.until.is_some() {
        duration.push_str(" Replaying the changes since the backup adds to it.");
    }
    let (changes, safety, undo) = match &spec.part {
        Part::MysqlDatabase(_) | Part::PostgresqlDatabase(_) => {
            let written = spec.written().unwrap_or_default();
            if exists && spec.target.is_none() {
                (
                    format!("The database {written} is replaced by {state}.{maintenance}"),
                    with_safety.to_owned(),
                    restore_safety.to_owned(),
                )
            } else if let (Some(new), Some(db)) = (&spec.target, spec.database()) {
                (
                    format!("A new database {new} is created with {state} of {db}. {db} stays as it is."),
                    "Nothing is replaced, so no safety copy is needed.".to_owned(),
                    format!("{new} is a copy; nothing else changes."),
                )
            } else {
                (
                    format!("The database {written} is created from {state}."),
                    "Nothing is replaced, so no safety copy is needed.".to_owned(),
                    "Nothing else changes.".to_owned(),
                )
            }
        }
        Part::MysqlServer => (
            format!(
                "Every MySQL database in {state} is replaced{}. Databases that are not in the backup stay. Stop the applications first.",
                if spec.with_accounts {
                    ", and the accounts of the projects get their passwords from the backup"
                } else {
                    ""
                }
            ),
            with_safety.to_owned(),
            restore_safety.to_owned(),
        ),
        Part::PostgresqlServer => (
            format!(
                "The whole PostgreSQL server, every project, is set back to {state}. Changes after that time are kept aside on the server, not in it. Stop the applications first."
            ),
            "The present data directory is kept aside on the server, and put back if the recovery fails.".to_owned(),
            "The result names the data directory that was kept aside; putting it back undoes the recovery.".to_owned(),
        ),
        Part::Redis(name) => (
            format!("The data of the Redis of {name} is replaced by {state}. It stops meanwhile."),
            if exists {
                with_safety.to_owned()
            } else {
                "The Redis does not exist, so it is created first and nothing is replaced.".to_owned()
            },
            if exists {
                restore_safety.to_owned()
            } else {
                "Nothing else changes.".to_owned()
            },
        ),
        Part::Everything => (
            format!(
                "Every MySQL database of {state} is replaced, and the accounts of the projects get their passwords from the backup. \
                 PostgreSQL databases that exist now stay as they are; those that are missing are restored. Every Redis of \
                 the backup is replaced. This is for a server that lost its data; stop the applications first."
            ),
            "Each part that exists now is stored as a safety copy before it is replaced. A part that fails does not stop the others.".to_owned(),
            "Each safety copy is listed in the result and can be restored on its own.".to_owned(),
        ),
    };
    Review {
        changes,
        safety,
        duration,
        undo,
        confirm: spec.confirmation(),
    }
}

// -------------------------------------------------------------------------------------------------------------------
// MySQL dumps, line by line

/// A line without its line break, as awk sees `$0`.
fn bare(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\n").unwrap_or(line)
}

const SECTION: &[u8] = b"-- Current Database: `";

/// The quoted name of a section header line (without its line break), as mysqldump writes it: the line starts with
/// [`SECTION`] and ends with a backtick. The check of a backup and the restore of one database decide alike, so a
/// routine body line such as ``-- Current Database: `x` `` followed by a space is content to both.
fn section_name(l: &[u8]) -> Option<&[u8]> {
    if l.len() > SECTION.len() && l.starts_with(SECTION) && l.ends_with(b"`") {
        Some(&l[SECTION.len()..l.len() - 1])
    } else {
        None
    }
}

/// `check_full`: the names of the dump's sections, and its last line. The dump is complete, and its sections are
/// exactly the databases of the manifest in order (twice when it has views), or the restore is refused: a header that
/// somebody put inside a stored procedure would otherwise count as a real one.
#[derive(Debug, Default)]
pub struct Sections {
    names: Vec<Vec<u8>>,
    last: Vec<u8>,
}

impl Sections {
    pub fn feed(&mut self, line: &[u8]) {
        let l = bare(line);
        if let Some(name) = section_name(l) {
            self.names.push(name.to_vec());
        }
        self.last.clear();
        self.last.extend_from_slice(l);
    }

    /// `databases` are the manifest's, in its order; `views` is its count of views.
    pub fn verdict(&self, databases: &[String], views: u64) -> Result<(), String> {
        if !self.last.starts_with(b"-- Dump completed") {
            return Err("the dump is incomplete".into());
        }
        let mut expected: Vec<Vec<u8>> = databases
            .iter()
            .map(|d| d.replace('`', "``").into_bytes())
            .collect();
        if views > 0 {
            expected.extend(expected.clone());
        }
        if self.names != expected {
            return Err(
                "the sections of the dump do not match its manifest; the restore is refused".into(),
            );
        }
        Ok(())
    }

    /// [`Self::verdict`] while the backup is made, with the cause named for the operator: a dump the restore would
    /// refuse is not kept. A section header the manifest does not have comes from a line of a stored routine, trigger
    /// or event that reads like one; mysqldump writes their bodies as they are, so a project could otherwise make every
    /// restore of the server's MySQL fail without anybody noticing before the restore.
    pub fn backup_verdict(&self, databases: &[String], views: u64) -> Result<(), String> {
        let Err(why) = self.verdict(databases, views) else {
            return Ok(());
        };
        let mut expected: Vec<Vec<u8>> = databases
            .iter()
            .map(|d| d.replace('`', "``").into_bytes())
            .collect();
        if views > 0 {
            expected.extend(expected.clone());
        }
        let at = self
            .names
            .iter()
            .zip(&expected)
            .position(|(n, e)| n != e)
            .unwrap_or_else(|| self.names.len().min(expected.len()));
        let Some(stray) = self.names.get(at) else {
            return Err(format!("{why}: a restore would refuse this dump"));
        };
        let after = at
            .checked_sub(1)
            .and_then(|i| self.names.get(i))
            .map(|n| format!(" (in the dump after the start of `{}`)", shown(n)))
            .unwrap_or_default();
        Err(format!(
            "a stored routine, trigger or event{after} holds the line \"-- Current Database: `{}`\", which a restore takes \
             for the start of a database, so every restore from this dump would be refused. Change that line, then back \
             up again",
            shown(stray)
        ))
    }
}

/// A name from a dump for a message: at most 64 characters, control characters replaced.
fn shown(name: &[u8]) -> String {
    String::from_utf8_lossy(name)
        .chars()
        .take(64)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// `extract_section DATABASE`: the session settings and one database's sections of a full dump, without the DROP
/// DATABASE, CREATE DATABASE and USE at their top, so they load into any database.
#[derive(Debug)]
pub struct SectionFilter {
    header: Vec<u8>,
    started: bool,
    inside: bool,
    top: bool,
}

impl SectionFilter {
    pub fn new(database: &str) -> Self {
        let mut header = SECTION.to_vec();
        header.extend_from_slice(database.replace('`', "``").as_bytes());
        header.push(b'`');
        SectionFilter {
            header,
            started: false,
            inside: false,
            top: false,
        }
    }

    /// Appends the line to `out` when it belongs to the section.
    pub fn feed(&mut self, line: &[u8], out: &mut Vec<u8>) {
        let l = bare(line);
        if section_name(l).is_some() {
            self.started = true;
            self.inside = l == self.header.as_slice();
            self.top = self.inside;
            return;
        }
        if !self.started {
            if l.starts_with(b"/*!") || l.starts_with(b"SET ") {
                push_line(out, l);
            }
            return;
        }
        if !self.inside {
            return;
        }
        if l.starts_with(b"-- Dump completed") {
            self.inside = false;
            return;
        }
        if self.top
            && (l.is_empty()
                || l == b"--"
                || l.starts_with(b"CREATE DATABASE ")
                || l.starts_with(b"USE `")
                || l.starts_with(b"/*!40000 DROP DATABASE "))
        {
            return;
        }
        self.top = false;
        push_line(out, l);
    }
}

fn push_line(out: &mut Vec<u8>, l: &[u8]) {
    out.extend_from_slice(l);
    out.push(b'\n');
}

static ALTER_DATABASE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r"^ALTER DATABASE `[^`]*` CHARACTER SET [A-Za-z0-9_]+ COLLATE [A-Za-z0-9_]+ ;;?$",
    )
    .unwrap_or_else(|_| unreachable!())
});
static STATEMENT_END: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(r";[ \t\r\x0b\x0c]*$").unwrap_or_else(|_| unreachable!())
});

/// The `DEFINER` of a stored object as mysqldump writes it at the start of a line: `CREATE DEFINER=…` (routines),
/// `/*!50013 DEFINER=…` (views), `/*!50003 CREATE*/ /*!50017 DEFINER=…` (triggers) and `/*!50106 CREATE*/
/// /*!50117 DEFINER=…` (events).
static DEFINER: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r"(?i)^((?:/\*!\d{5} CREATE\*/ )?(?:/\*!\d{5} |CREATE ))DEFINER\s*=\s*(?:`(?:[^`]|``)*`|'(?:[^'\\]|\\.|'')*'|[A-Za-z0-9_$.-]+)\s*@\s*(?:`(?:[^`]|``)*`|'(?:[^'\\]|\\.|'')*'|[A-Za-z0-9_$.%:-]+)",
    )
    .unwrap_or_else(|_| unreachable!())
});

/// `import_filter`: a dump from a file loads into the database it is imported into, as the project's own account.
/// The statements that name its own database go, and so does the GTID set of a server with GTIDs, which no project
/// may set, with mysqldump's switch of `SQL_LOG_BIN` around it: the import is written to the binary log like any
/// change of the project. mysqldump also switches the collation of the source database around routines, triggers and
/// events; those lines go as well. The `DEFINER` of a routine, view, trigger or event becomes `CURRENT_USER`, the
/// project's account, as a dump from another server names accounts of that server. None of this is the protection:
/// the importing account holds no right to name another definer, to replay a binary log, or to reach the databases
/// of another project, and the server refuses anything that tries.
#[derive(Debug, Default)]
pub struct ImportFilter {
    gtid: bool,
}

impl ImportFilter {
    pub fn feed(&mut self, line: &[u8], out: &mut Vec<u8>) {
        let l = bare(line);
        if self.gtid {
            if STATEMENT_END.is_match(l) {
                self.gtid = false;
            }
            return;
        }
        if l.starts_with(b"SET @@GLOBAL.GTID_PURGED") {
            if !STATEMENT_END.is_match(l) {
                self.gtid = true;
            }
            return;
        }
        if l.starts_with(b"CREATE DATABASE ")
            || l.starts_with(b"USE `")
            || l.starts_with(b"/*!40000 DROP DATABASE ")
            || l.starts_with(b"SET @@SESSION.SQL_LOG_BIN")
            || ALTER_DATABASE.is_match(l)
        {
            return;
        }
        match DEFINER.replace(line, &b"${1}DEFINER=CURRENT_USER"[..]) {
            std::borrow::Cow::Owned(rewritten) => out.extend_from_slice(&rewritten),
            std::borrow::Cow::Borrowed(_) => out.extend_from_slice(line),
        }
    }
}

/// The distinct `USE` lines of a dump: one that names two databases or more is refused.
#[derive(Debug, Default)]
pub struct UseCount(BTreeSet<Vec<u8>>);

impl UseCount {
    pub fn feed(&mut self, line: &[u8]) {
        let l = bare(line);
        if l.starts_with(b"USE `") {
            self.0.insert(l.to_vec());
        }
    }

    pub fn count(&self) -> usize {
        self.0.len()
    }
}

static BINLOG: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(r"SOURCE_LOG_FILE='([^']+)'.*SOURCE_LOG_POS=([0-9]+)")
        .unwrap_or_else(|_| unreachable!())
});

/// `binlog_position`: the first `SOURCE_LOG_FILE` and `SOURCE_LOG_POS` of a dump's header.
#[derive(Debug, Default)]
pub struct BinlogPosition(Option<(String, u64)>);

impl BinlogPosition {
    pub fn feed(&mut self, line: &[u8]) {
        if self.0.is_some() {
            return;
        }
        if let Some(c) = BINLOG.captures(line) {
            let file = String::from_utf8_lossy(&c[1]).into_owned();
            let pos = String::from_utf8_lossy(&c[2]).parse::<u64>().ok();
            if let Some(pos) = pos {
                self.0 = Some((file, pos));
            }
        }
    }

    /// The file and position, when the file is a binary log of this server's naming.
    pub fn get(&self) -> Option<(&str, u64)> {
        self.0
            .as_ref()
            .filter(|(f, _)| valid_binlog(f))
            .map(|(f, p)| (f.as_str(), *p))
    }
}

/// `mysql-bin.000042`.
pub fn valid_binlog(name: &str) -> bool {
    name.strip_prefix("mysql-bin.")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The binary logs to replay: those from `start` on, in the order `SHOW BINARY LOGS` lists them. Empty when `start`
/// is gone.
pub fn binlogs_from(listed: &str, start: &str) -> Vec<String> {
    let mut seen = false;
    let mut out = Vec::new();
    for name in listed.lines().filter_map(|l| l.split('\t').next()) {
        if name == start {
            seen = true;
        }
        if seen && valid_binlog(name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// What a file holds: a gzip stream or not, and inside a PostgreSQL custom-format dump or SQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFormat {
    Sql,
    PgDump,
}

/// The two first bytes of a gzip stream.
pub fn is_gzip(head: &[u8]) -> bool {
    head.starts_with(&[0x1f, 0x8b])
}

/// The format, from the first bytes of the (uncompressed) content.
pub fn file_format(head: &[u8]) -> FileFormat {
    if head.starts_with(b"PGDMP") {
        FileFormat::PgDump
    } else {
        FileFormat::Sql
    }
}

// -------------------------------------------------------------------------------------------------------------------
// The roles of a PostgreSQL backup

/// A token of `pg_dumpall --globals-only`, which writes SQL with `standard_conforming_strings` on: words, `"..."`
/// identifiers and `'...'` literals (a doubled quote inside stands for one), numbers and punctuation.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    /// An unquoted word, as written (`[A-Za-z_][A-Za-z0-9_$]*`).
    Word(String),
    /// A `"..."` identifier, without its quotes.
    Quoted(String),
    /// A `'...'` literal, without its quotes.
    Literal(String),
    /// A number, as written (`-1`, `64`).
    Number(String),
    /// `,`, `.`, `=`, `(` or `)`.
    Punct(char),
}

/// The statements of a globals dump, as tokens. A value or a name that spans lines stays inside its token, so text that a
/// role stored in its settings or its name never becomes a statement. A psql meta-command at the start of a line
/// (`\restrict`, `\unrestrict`) is skipped. Anything else this lexer does not know refuses the whole dump: a backslash
/// inside a line, an `E'...'` string, an unterminated quote.
fn pg_statements(dump: &str) -> Result<Vec<Vec<Tok>>, String> {
    let c: Vec<char> = dump.chars().collect();
    let mut out = Vec::new();
    let mut stmt: Vec<Tok> = Vec::new();
    let mut line_start = true;
    let mut i = 0;
    // The text of a quoted token from `c[i]` (its opening quote): `None` when it does not end.
    let quoted = |i: &mut usize, q: char| -> Option<String> {
        let mut s = String::new();
        *i += 1;
        while *i < c.len() {
            if c[*i] == q {
                if c.get(*i + 1) == Some(&q) {
                    s.push(q);
                    *i += 2;
                    continue;
                }
                *i += 1;
                return Some(s);
            }
            s.push(c[*i]);
            *i += 1;
        }
        None
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            '\n' => {
                line_start = true;
                i += 1;
                continue;
            }
            ' ' | '\t' | '\r' => {
                i += 1;
                continue;
            }
            '\\' if line_start && stmt.is_empty() => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '-' if c.get(i + 1) == Some(&'-') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        line_start = false;
        match ch {
            ';' => {
                if !stmt.is_empty() {
                    out.push(std::mem::take(&mut stmt));
                }
                i += 1;
            }
            '\'' | '"' => {
                let text = quoted(&mut i, ch).ok_or("a quoted value does not end")?;
                stmt.push(if ch == '"' {
                    if text.is_empty() {
                        return Err("an empty quoted name".to_owned());
                    }
                    Tok::Quoted(text)
                } else {
                    Tok::Literal(text)
                });
            }
            ',' | '.' | '=' | '(' | ')' => {
                stmt.push(Tok::Punct(ch));
                i += 1;
            }
            '-' | '0'..='9' => {
                let start = i;
                i += 1;
                while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                    i += 1;
                }
                let n: String = c[start..i].iter().collect();
                if n == "-" {
                    return Err("a lone minus sign".to_owned());
                }
                stmt.push(Tok::Number(n));
            }
            'A'..='Z' | 'a'..='z' | '_' => {
                let start = i;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_' || c[i] == '$') {
                    i += 1;
                }
                // `E'...'`, `U&'...'`, `B'...'` and the like: pg_dumpall writes none of them with standard strings.
                if matches!(c.get(i), Some('\'' | '"' | '&')) {
                    return Err("a prefixed string".to_owned());
                }
                stmt.push(Tok::Word(c[start..i].iter().collect()));
            }
            '\\' => return Err("a backslash outside a quoted value".to_owned()),
            other => return Err(format!("the character {other:?} outside a quoted value")),
        }
    }
    if !stmt.is_empty() {
        return Err("the last statement does not end".to_owned());
    }
    Ok(out)
}

fn kw(t: Option<&Tok>, k: &str) -> bool {
    matches!(t, Some(Tok::Word(w)) if w.eq_ignore_ascii_case(k))
}

/// A name and its SQL: a word folds to lower case, as PostgreSQL folds it; a quoted name is quoted again.
fn pg_name(t: Option<&Tok>) -> Option<(String, String)> {
    match t? {
        Tok::Word(w) => {
            let w = w.to_ascii_lowercase();
            Some((w.clone(), w))
        }
        Tok::Quoted(q) => Some((q.clone(), format!("\"{}\"", q.replace('"', "\"\"")))),
        _ => None,
    }
}

/// A literal for psql. The plan turns `standard_conforming_strings` on first, as pg_dump does, so a backslash is
/// itself and only a quote is doubled.
fn pg_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The attributes after `ALTER ROLE ... WITH`, written again: `Err` for one this plan does not know. The bool is true
/// when the dump gives SUPERUSER, REPLICATION or BYPASSRLS, in any case.
fn pg_role_attributes(attrs: &[Tok]) -> Result<(String, bool), ()> {
    const PLAIN: [&str; 11] = [
        "NOSUPERUSER",
        "INHERIT",
        "NOINHERIT",
        "CREATEROLE",
        "NOCREATEROLE",
        "CREATEDB",
        "NOCREATEDB",
        "LOGIN",
        "NOLOGIN",
        "NOREPLICATION",
        "NOBYPASSRLS",
    ];
    let mut parts = Vec::new();
    let mut privileged = false;
    let mut i = 0;
    while i < attrs.len() {
        let Tok::Word(w) = &attrs[i] else {
            return Err(());
        };
        let w = w.to_ascii_uppercase();
        if PLAIN.contains(&w.as_str()) {
            parts.push(w);
        } else if ["SUPERUSER", "REPLICATION", "BYPASSRLS"].contains(&w.as_str()) {
            privileged = true;
        } else if w == "CONNECTION" && kw(attrs.get(i + 1), "LIMIT") {
            let Some(Tok::Number(n)) = attrs.get(i + 2) else {
                return Err(());
            };
            n.parse::<i32>().map_err(|_| ())?;
            parts.push(format!("CONNECTION LIMIT {n}"));
            i += 2;
        } else if w == "PASSWORD" {
            match attrs.get(i + 1) {
                Some(Tok::Literal(p)) => parts.push(format!("PASSWORD {}", pg_literal(p))),
                t if kw(t, "NULL") => parts.push("PASSWORD NULL".to_owned()),
                _ => return Err(()),
            }
            i += 1;
        } else if w == "VALID" && kw(attrs.get(i + 1), "UNTIL") {
            let Some(Tok::Literal(t)) = attrs.get(i + 2) else {
                return Err(());
            };
            parts.push(format!("VALID UNTIL {}", pg_literal(t)));
            i += 2;
        } else {
            return Err(());
        }
        i += 1;
    }
    Ok((parts.join(" "), privileged))
}

/// `SET <parameter> TO <values>` after `ALTER ROLE ...`, written again; `None` for one this plan does not take.
fn pg_role_setting(t: &[Tok]) -> Option<String> {
    let mut i = 0;
    let mut name = String::new();
    loop {
        match t.get(i)? {
            Tok::Word(w) => name.push_str(w),
            Tok::Quoted(q) => name.push_str(&format!("\"{}\"", q.replace('"', "\"\""))),
            _ => return None,
        }
        i += 1;
        if t.get(i) == Some(&Tok::Punct('.')) {
            name.push('.');
            i += 1;
        } else {
            break;
        }
    }
    // Libraries load into every session of the role, with the server's rights.
    if name.to_ascii_lowercase().contains("preload_libraries") {
        return None;
    }
    if !(kw(t.get(i), "TO") || t.get(i) == Some(&Tok::Punct('='))) {
        return None;
    }
    i += 1;
    let mut values = Vec::new();
    loop {
        values.push(match t.get(i)? {
            Tok::Literal(s) => pg_literal(s),
            Tok::Word(w) => w.clone(),
            Tok::Number(n) => n.clone(),
            _ => return None,
        });
        i += 1;
        match t.get(i) {
            None => break,
            Some(Tok::Punct(',')) => i += 1,
            Some(_) => return None,
        }
    }
    Some(format!("SET {name} TO {}", values.join(", ")))
}

/// What `pg_restore_globals` does with a `pg_dumpall --globals-only`: the roles of the backup that do not exist any
/// more are created, with their attributes, settings and memberships. Existing roles, `postgres` and `pg_*` are never
/// touched; a role the dump gives SUPERUSER, REPLICATION, BYPASSRLS or an attribute the plan does not know is refused,
/// because no project can create one. The statements are written again from what the plan read, never copied from the
/// dump, and a dump the plan cannot read creates nothing.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GlobalsPlan {
    pub created: Vec<String>,
    pub refused: Vec<String>,
    /// The statements, in order: the roles, their attributes, their settings, their memberships.
    pub sql: String,
    /// Why the dump could not be read; the plan is then empty.
    pub unreadable: Option<String>,
}

impl GlobalsPlan {
    pub fn new(dump: &str, existing: &BTreeSet<String>) -> Self {
        let statements = match pg_statements(dump) {
            Ok(s) => s,
            Err(why) => {
                return GlobalsPlan {
                    unreadable: Some(why),
                    ..GlobalsPlan::default()
                };
            }
        };
        let is = |s: &[Tok], words: &[&str]| words.iter().enumerate().all(|(i, w)| kw(s.get(i), w));
        // `ALTER ROLE <name> WITH ...`: the attributes written again, or `None` for a role to refuse.
        let mut attributes: BTreeMap<String, Option<String>> = BTreeMap::new();
        for s in &statements {
            if is(s, &["ALTER", "ROLE"])
                && kw(s.get(3), "WITH")
                && let Some((name, _)) = pg_name(s.get(2))
            {
                let written = match pg_role_attributes(&s[4..]) {
                    Ok((attrs, false)) => Some(attrs),
                    Ok((_, true)) | Err(()) => None,
                };
                // A role that one statement makes privileged stays refused.
                let refused = matches!(attributes.get(&name), Some(None));
                attributes.insert(name, if refused { None } else { written });
            }
        }
        let system = |n: &str| n == "postgres" || n.starts_with("pg_");
        // A name with a control character is refused: no project creates one, and logs would show it wrongly.
        let odd = |n: &str| n.chars().any(char::is_control);
        let mut created: BTreeMap<String, String> = BTreeMap::new();
        let mut refused = BTreeSet::new();
        let (mut create, mut alters, mut sets, mut grants) =
            (String::new(), String::new(), String::new(), String::new());
        for s in &statements {
            if is(s, &["CREATE", "ROLE"]) && s.len() == 3 {
                let Some((name, sql)) = pg_name(s.get(2)) else {
                    continue;
                };
                if system(&name) || existing.contains(&name) || created.contains_key(&name) {
                    continue;
                }
                if odd(&name) || matches!(attributes.get(&name), Some(None)) {
                    refused.insert(name);
                    continue;
                }
                create.push_str(&format!("CREATE ROLE {sql};\n"));
                created.insert(name, sql);
            }
        }
        for s in &statements {
            if is(s, &["ALTER", "ROLE"]) {
                let Some((name, _)) = pg_name(s.get(2)) else {
                    continue;
                };
                let Some(role) = created.get(&name) else {
                    continue;
                };
                if kw(s.get(3), "WITH") {
                    if let Some(Some(attrs)) = attributes.get(&name)
                        && !attrs.is_empty()
                    {
                        alters.push_str(&format!("ALTER ROLE {role} WITH {attrs};\n"));
                    }
                } else if kw(s.get(3), "IN") && kw(s.get(4), "DATABASE") && kw(s.get(6), "SET") {
                    if let (Some((_, db)), Some(set)) =
                        (pg_name(s.get(5)), pg_role_setting(&s[7..]))
                    {
                        sets.push_str(&format!("ALTER ROLE {role} IN DATABASE {db} {set};\n"));
                    }
                } else if kw(s.get(3), "SET")
                    && let Some(set) = pg_role_setting(&s[4..])
                {
                    sets.push_str(&format!("ALTER ROLE {role} {set};\n"));
                }
            } else if kw(s.first(), "GRANT") && kw(s.get(2), "TO") {
                let (Some((role, role_sql)), Some((member, member_sql))) =
                    (pg_name(s.get(1)), pg_name(s.get(3)))
                else {
                    continue;
                };
                if system(&role) || system(&member) {
                    continue;
                }
                if !created.contains_key(&role) && !created.contains_key(&member) {
                    continue;
                }
                let mut i = 4;
                let mut options = String::new();
                if kw(s.get(i), "WITH") {
                    i += 1;
                    while let Some(t) = s.get(i) {
                        match t {
                            Tok::Punct(',') => options.push(','),
                            Tok::Word(w)
                                if ["ADMIN", "OPTION", "INHERIT", "SET", "TRUE", "FALSE"]
                                    .contains(&w.to_ascii_uppercase().as_str()) =>
                            {
                                options.push(' ');
                                options.push_str(&w.to_ascii_uppercase());
                            }
                            _ => break,
                        }
                        i += 1;
                    }
                    if options.is_empty() {
                        continue;
                    }
                }
                let (grantor, grantor_sql) = if kw(s.get(i), "GRANTED") && kw(s.get(i + 1), "BY") {
                    let Some(g) = pg_name(s.get(i + 2)) else {
                        continue;
                    };
                    i += 3;
                    g
                } else {
                    ("postgres".to_owned(), "postgres".to_owned())
                };
                if i != s.len() || (!existing.contains(&grantor) && !created.contains_key(&grantor))
                {
                    continue;
                }
                let with = if options.is_empty() {
                    String::new()
                } else {
                    format!(" WITH{options}")
                };
                grants.push_str(&format!(
                    "GRANT {role_sql} TO {member_sql}{with} GRANTED BY {grantor_sql};\n"
                ));
            }
        }
        let mut sql = String::new();
        if !created.is_empty() {
            // Password hashes must not reach the server log, not even as failed statements.
            sql.push_str("SET log_statement = 'none';\nSET log_min_duration_statement = -1;\nSET log_min_error_statement = panic;\n");
            sql.push_str("SET standard_conforming_strings = on;\n");
            sql.push_str(&create);
            sql.push_str(&alters);
            sql.push_str(&sets);
            sql.push_str(&grants);
        }
        GlobalsPlan {
            created: created.into_keys().collect(),
            refused: refused.into_iter().collect(),
            sql,
            unreadable: None,
        }
    }
}

// -------------------------------------------------------------------------------------------------------------------
// Export files

/// `db-project export`: `DATABASE-ENGINE-STAMP.sql.gz` for MySQL, `.pgdump` for PostgreSQL.
pub fn export_file(database: &str, engine: &str, now: DateTime<Utc>) -> String {
    let ext = if engine == "mysql" {
        "sql.gz"
    } else {
        "pgdump"
    };
    format!("{database}-{engine}-{}.{ext}", now.format("%Y%m%dT%H%M%SZ"))
}

static EXPORT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z0-9_-]{1,64})-(mysql|postgresql)-([0-9]{8}T[0-9]{6}Z)\.(sql\.gz|pgdump)$")
        .unwrap_or_else(|_| unreachable!())
});

/// A name `export_file` gives: the only names `export_read` serves. No path, no dot files, nothing else.
pub fn valid_export_file(name: &str) -> bool {
    EXPORT_NAME.captures(name).is_some_and(|c| {
        (&c[2] == "mysql") == (&c[4] == "sql.gz")
            && NaiveDateTime::parse_from_str(&c[3], "%Y%m%dT%H%M%SZ").is_ok()
    })
}

/// The path of an export file; `None` for a name `export_file` never gives.
pub fn export_path(name: &str) -> Option<String> {
    valid_export_file(name).then(|| format!("{EXPORTS_DIR}/{name}"))
}

/// The path of an uploaded dump: coolify-rs names it after the upload's UUID.
pub fn import_path(upload: &str) -> Option<String> {
    crate::protocol::is_id(upload).then(|| format!("{IMPORTS_DIR}/{upload}.upload"))
}

/// The engine directory of an export, from its name.
pub fn export_engine(name: &str) -> Option<&'static str> {
    let c = EXPORT_NAME.captures(name)?;
    Some(if &c[2] == "mysql" {
        "mysql"
    } else {
        "postgresql"
    })
}

/// How many days an export is kept before the maintenance window removes it.
pub const EXPORT_DAYS: i64 = 7;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-03T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn spec(v: Value) -> Result<Spec, Refusal> {
        Spec::from_args(v.as_object().unwrap(), now())
    }

    fn field(v: Value) -> &'static str {
        spec(v).unwrap_err().field
    }

    #[test]
    fn a_request_names_its_backup_and_where_it_is_or_a_point_in_time() {
        let checked = |v: Value| spec(v).and_then(|s| s.check_request());
        assert!(
            checked(json!({"item": "redis/shop", "run": "20261202T020000Z", "from": "server"}))
                .is_ok()
        );
        assert!(
            checked(json!({"item": "managed-mysql/shop", "until": "2026-12-03 10:00:00"})).is_ok()
        );
        assert!(checked(json!({"item": "managed-postgresql", "until": "latest"})).is_ok());
        // The command line takes these; a request from coolify-rs does not.
        for (args, field) in [
            (
                json!({"item": "redis/shop", "run": "20261202T020000Z"}),
                "from",
            ),
            (json!({"item": "redis/shop"}), "run"),
            (json!({"item": "everything"}), "run"),
            (
                json!({"item": "managed-mysql/shop", "until": "2026-12-03 10:00:00", "from": "s3"}),
                "from",
            ),
        ] {
            assert!(spec(args.clone()).is_ok(), "{args}");
            assert_eq!(checked(args.clone()).unwrap_err().field, field, "{args}");
        }
    }

    #[test]
    fn a_backup_restores_its_databases_and_redis_not_its_accounts_roles_or_files() {
        let items = json!([
            {"item": "files", "size": 10},
            {"item": "managed-mysql/full", "size": 1000, "kind": "managed-mysql", "databases": {"shop": "CHARACTER SET utf8mb4", "crm_t_one": "x"}},
            {"item": "managed-mysql/accounts", "size": 5},
            {"item": "managed-postgresql/blog", "size": 200, "kind": "managed-postgresql"},
            {"item": "managed-postgresql/globals", "size": 3},
            {"item": "redis/shop", "size": 40, "kind": "redis"},
        ]);
        let r = restorable(items.as_array().unwrap());
        let names: Vec<&str> = r.iter().map(|x| x.item.as_str()).collect();
        assert_eq!(
            names,
            [
                "managed-mysql",
                "managed-mysql/crm_t_one",
                "managed-mysql/shop",
                "managed-postgresql/blog",
                "redis/shop",
                "everything"
            ]
        );
        assert_eq!(r[0].size, Some(1000));
        assert_eq!(r[1].size, None);
        assert_eq!(r[1].source, "managed-mysql/full");
        assert_eq!(r.last().unwrap().size, Some(1240));
        assert!(restorable(json!([{"item": "files", "size": 1}]).as_array().unwrap()).is_empty());
    }

    #[test]
    fn every_part_of_a_backup_has_a_name_and_bad_names_are_refused() {
        for (item, part) in [
            ("managed-mysql", Part::MysqlServer),
            ("managed-mysql/full", Part::MysqlServer),
            ("managed-mysql/shop", Part::MysqlDatabase("shop".into())),
            ("managed-postgresql", Part::PostgresqlServer),
            (
                "managed-postgresql/blog",
                Part::PostgresqlDatabase("blog".into()),
            ),
            ("redis/shop", Part::Redis("shop".into())),
            ("everything", Part::Everything),
        ] {
            assert_eq!(Part::parse(item).unwrap(), part, "{item}");
        }
        for bad in [
            "managed-mysql/mysql",
            "managed-mysql/managed",
            "managed-mysql/a b",
            "managed-mysql/../x",
            "managed-postgresql/postgres",
            "managed-postgresql/globals",
            "managed-postgresql/Blog",
            "redis/x",
            "files",
            "",
        ] {
            assert!(Part::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Part::MysqlServer.item(), "managed-mysql");
    }

    #[test]
    fn the_preconditions_of_the_protocol_hold() {
        // A run without from is looked for in every repository, S3 first when it is the primary (db-restore --run).
        assert!(spec(json!({"item": "redis/shop", "run": "20261202T020000Z"})).is_ok());
        assert!(
            spec(json!({"item": "redis/shop", "run": "20261202T020000Z", "from": "server"}))
                .is_ok()
        );
        assert_eq!(
            field(json!({"item": "redis/shop", "run": "20261202T020000Z", "from": "tape"})),
            "from"
        );
        assert_eq!(
            field(json!({"item": "redis/shop", "run": "../x", "from": "server"})),
            "run"
        );
        // MySQL to a point in time needs one database.
        assert_eq!(
            field(json!({"item": "managed-mysql", "until": "2026-12-03 10:00:00"})),
            "until"
        );
        assert!(
            spec(json!({"item": "managed-mysql/shop", "until": "2026-12-03 10:00:00"})).is_ok()
        );
        // Redis has no point in time and no new name.
        assert_eq!(
            field(json!({"item": "redis/shop", "until": "2026-12-03 10:00:00"})),
            "until"
        );
        assert_eq!(field(json!({"item": "redis/shop", "as": "shop2"})), "as");
        // as: one database, a name of its own, a valid one.
        assert_eq!(
            field(json!({"item": "managed-mysql/shop", "as": "shop"})),
            "as"
        );
        assert_eq!(
            field(json!({"item": "managed-mysql/shop", "as": "mysql"})),
            "as"
        );
        assert_eq!(
            field(json!({"item": "managed-postgresql/blog", "as": "Blog"})),
            "as"
        );
        assert!(spec(json!({"item": "managed-postgresql/blog", "as": "blog_copy"})).is_ok());
        // with_accounts only with every MySQL database.
        assert_eq!(
            field(json!({"item": "managed-mysql/shop", "with_accounts": true})),
            "with_accounts"
        );
        assert!(spec(json!({"item": "managed-mysql", "with_accounts": true})).is_ok());
        // The whole PostgreSQL server: a time or the newest state, never a backup.
        assert_eq!(field(json!({"item": "managed-postgresql"})), "until");
        assert!(spec(json!({"item": "managed-postgresql", "until": "latest"})).is_ok());
        assert_eq!(
            field(
                json!({"item": "managed-postgresql", "until": "latest", "run": "20261202T020000Z", "from": "s3"})
            ),
            "run"
        );
        // A point in time of one PostgreSQL database comes from the archive: no run.
        assert_eq!(
            field(
                json!({"item": "managed-postgresql/blog", "until": "2026-12-03 10:00:00", "run": "20261202T020000Z", "from": "s3"})
            ),
            "run"
        );
        assert_eq!(
            field(json!({"item": "managed-postgresql/blog", "until": "latest"})),
            "until"
        );
        // Times: real ones, in the past, after the backup.
        assert_eq!(
            field(json!({"item": "managed-mysql/shop", "until": "2026-12-03 13:00:00"})),
            "until"
        );
        assert_eq!(
            field(json!({"item": "managed-mysql/shop", "until": "2026-02-30 10:00:00"})),
            "until"
        );
        assert_eq!(
            field(
                json!({"item": "managed-mysql/shop", "until": "2026-12-02 01:00:00", "run": "20261202T020000Z", "from": "server"})
            ),
            "until"
        );
        assert_eq!(
            field(
                json!({"item": "managed-mysql/shop", "until": "2026-12-02 03:00:00", "run": "20261202T020000Z-safety", "from": "server"})
            ),
            "run"
        );
        assert_eq!(field(json!({})), "item");
        assert_eq!(field(json!({"item": 5})), "item");
    }

    #[test]
    fn the_confirmation_is_the_name_written_or_a_phrase_for_a_whole_server() {
        let s = spec(json!({"item": "managed-mysql/shop", "as": "shop_copy"})).unwrap();
        assert_eq!(s.confirmation(), "shop_copy");
        assert_eq!(
            Spec::of(Part::MysqlDatabase("shop".into())).confirmation(),
            "shop"
        );
        assert_eq!(Spec::of(Part::MysqlServer).confirmation(), "RESTORE ALL");
        assert_eq!(
            Spec::of(Part::PostgresqlServer).confirmation(),
            "RESTORE POSTGRESQL"
        );
        assert_eq!(Spec::of(Part::Everything).confirmation(), "EVERYTHING");
        assert_eq!(Spec::of(Part::Redis("shop".into())).confirmation(), "shop");
    }

    #[test]
    fn arguments_go_and_come_back_unchanged() {
        let s = spec(json!({"item": "managed-mysql/shop", "run": "20261202T020000Z", "from": "s3", "as": "shop_x", "until": "2026-12-03 10:00:00"})).unwrap();
        assert_eq!(Spec::from_args(&s.args(), now()).unwrap(), s);
        let undo = Undo {
            item: "managed-mysql/shop".into(),
            run: "20261203T110000Z-safety".into(),
            from: Repository::Server,
        };
        let u = undo.spec().unwrap();
        assert_eq!(u.run.as_deref(), Some("20261203T110000Z-safety"));
        assert!(Spec::from_args(&u.args(), now()).is_ok());
    }

    fn run(name: &str, status: RunStatus) -> Run {
        Run {
            run: name.into(),
            status: Some(status),
        }
    }

    #[test]
    fn a_point_in_time_starts_from_the_newest_complete_backup_before_it() {
        let runs = [
            run("20261201T020000Z", RunStatus::Complete),
            run("20261202T020000Z", RunStatus::Partial),
            run("20261202T100000Z-safety", RunStatus::Safety),
            run("20261203T020000Z", RunStatus::Complete),
        ];
        let at = |t: &str| Until::Time(t.into()).epoch();
        assert_eq!(
            select_run(&runs, None, at("2026-12-02 12:00:00")).as_deref(),
            Some("20261201T020000Z")
        );
        assert_eq!(
            select_run(&runs, None, at("2026-12-03 03:00:00")).as_deref(),
            Some("20261203T020000Z")
        );
        assert_eq!(select_run(&runs, None, at("2026-12-01 01:00:00")), None);
        assert_eq!(
            select_run(&runs, None, None).as_deref(),
            Some("20261203T020000Z")
        );
        assert_eq!(
            select_run(&runs, Some("20261202T100000Z-safety"), None).as_deref(),
            Some("20261202T100000Z-safety")
        );
        assert_eq!(select_run(&runs, Some("20261130T020000Z"), None), None);
    }

    const DUMP: &str = "-- MySQL dump 10.13
/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
SET @@SESSION.SQL_LOG_BIN= 0;
-- CHANGE REPLICATION SOURCE TO SOURCE_LOG_FILE='mysql-bin.000003', SOURCE_LOG_POS=4711;

--
-- Current Database: `shop`
--

/*!40000 DROP DATABASE IF EXISTS `shop`*/;

CREATE DATABASE /*!32312 IF NOT EXISTS*/ `shop` /*!40100 DEFAULT CHARACTER SET utf8mb4 */;

USE `shop`;
CREATE TABLE `orders` (id int);
INSERT INTO `orders` VALUES (1),(2);

--
-- Current Database: `crm`
--

/*!40000 DROP DATABASE IF EXISTS `crm`*/;

CREATE DATABASE /*!32312 IF NOT EXISTS*/ `crm`;

USE `crm`;
CREATE TABLE `notes` (id int);

--
-- Current Database: `shop`
--

USE `shop`;
CREATE VIEW `v` AS SELECT 1;

--
-- Current Database: `crm`
--

USE `crm`;
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;
-- Dump completed on 2026-12-03 02:00:01
";

    fn sections(dump: &str) -> Sections {
        let mut s = Sections::default();
        for l in dump.split_inclusive('\n') {
            s.feed(l.as_bytes());
        }
        s
    }

    #[test]
    fn a_dump_is_checked_against_its_manifest() {
        let dbs = ["shop".to_owned(), "crm".to_owned()];
        assert_eq!(sections(DUMP).verdict(&dbs, 1), Ok(()));
        // Without views the sections come once.
        assert!(sections(DUMP).verdict(&dbs, 0).is_err());
        assert!(
            sections(DUMP)
                .verdict(&["crm".to_owned(), "shop".to_owned()], 1)
                .is_err()
        );
        let cut = DUMP.rsplit_once("-- Dump completed").unwrap().0;
        assert_eq!(
            sections(cut).verdict(&dbs, 1).unwrap_err(),
            "the dump is incomplete"
        );
        // A header hidden in a routine is one section too many.
        let planted = DUMP.replace(
            "CREATE TABLE `notes` (id int);",
            "CREATE TABLE `notes` (id int);\n-- Current Database: `mysql`",
        );
        assert!(sections(&planted).verdict(&dbs, 1).is_err());
    }

    #[test]
    fn a_backup_names_the_header_a_routine_planted_and_where() {
        let dbs = ["shop".to_owned(), "crm".to_owned()];
        assert_eq!(sections(DUMP).backup_verdict(&dbs, 1), Ok(()));
        // A routine of crm whose body has a line that reads like a section header.
        let planted = DUMP.replace(
            "CREATE TABLE `notes` (id int);",
            "CREATE TABLE `notes` (id int);\nDELIMITER ;;\nCREATE PROCEDURE `p`()\nBEGIN\n-- Current Database: `mysql`\nSELECT 1;\nEND ;;\nDELIMITER ;",
        );
        assert!(sections(&planted).verdict(&dbs, 1).is_err());
        assert_eq!(
            sections(&planted).backup_verdict(&dbs, 1).unwrap_err(),
            "a stored routine, trigger or event (in the dump after the start of `crm`) holds the line \"-- Current \
             Database: `mysql`\", which a restore takes for the start of a database, so every restore from this dump \
             would be refused. Change that line, then back up again"
        );
        // At the very end, after the last section; a name is shown without control characters, and short.
        let last = DUMP.replace(
            "/*!40103 SET TIME_ZONE",
            &format!(
                "-- Current Database: `x\u{7}{}`\n/*!40103 SET TIME_ZONE",
                "y".repeat(100)
            ),
        );
        let why = sections(&last).backup_verdict(&dbs, 1).unwrap_err();
        assert!(why.contains("after the start of `crm`"), "{why}");
        assert!(why.contains(&format!("`x?{}`", "y".repeat(62))), "{why}");
        // A dump that stopped is named as such.
        let cut = DUMP.rsplit_once("-- Dump completed").unwrap().0;
        assert_eq!(
            sections(cut).backup_verdict(&dbs, 1).unwrap_err(),
            "the dump is incomplete: a restore would refuse this dump"
        );
    }

    fn filter(dump: &str, db: &str) -> String {
        let mut f = SectionFilter::new(db);
        let mut out = Vec::new();
        for l in dump.split_inclusive('\n') {
            f.feed(l.as_bytes(), &mut out);
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn one_section_loads_into_any_database() {
        let shop = filter(DUMP, "shop");
        assert_eq!(
            shop,
            "/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
SET @@SESSION.SQL_LOG_BIN= 0;
CREATE TABLE `orders` (id int);
INSERT INTO `orders` VALUES (1),(2);

--
CREATE VIEW `v` AS SELECT 1;

--
"
        );
        let crm = filter(DUMP, "crm");
        assert!(crm.contains("CREATE TABLE `notes`"));
        assert!(!crm.contains("orders"));
        assert!(!crm.contains("USE `"));
        assert!(!crm.contains("Dump completed"));
        assert_eq!(filter(DUMP, "other").lines().count(), 2);
    }

    /// A line that only starts like a header is content to the restore of one database, as it is to the check of the
    /// backup, so the rest of the section still loads.
    #[test]
    fn a_line_that_only_starts_like_a_header_stays_in_the_section() {
        let line = "-- Current Database: `crm` ";
        let dump = DUMP.replace(
            "INSERT INTO `orders` VALUES (1),(2);\n",
            &format!("{line}\nINSERT INTO `orders` VALUES (1),(2);\n"),
        );
        assert_ne!(dump, DUMP);
        assert_eq!(sections(&dump).names, sections(DUMP).names);
        let shop = filter(&dump, "shop");
        assert!(
            shop.contains(&format!("{line}\nINSERT INTO `orders` VALUES (1),(2);")),
            "{shop}"
        );
        assert!(!filter(&dump, "crm").contains("orders"));
    }

    fn imported(dump: &str) -> String {
        let mut f = ImportFilter::default();
        let mut out = Vec::new();
        for l in dump.split_inclusive('\n') {
            f.feed(l.as_bytes(), &mut out);
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn an_import_drops_what_names_its_own_database_and_the_gtid_set() {
        let dump = "SET @@GLOBAL.GTID_PURGED=/*!80000 '+'*/ 'aaaaaaaa-0000-0000-0000-000000000000:1-5,\nbbbbbbbb-0000-0000-0000-000000000000:1-3';\nCREATE DATABASE `x`;\nUSE `x`;\n/*!40000 DROP DATABASE IF EXISTS `x`*/;\nALTER DATABASE `x` CHARACTER SET latin1 COLLATE latin1_swedish_ci ;\nCREATE TABLE g (id INT PRIMARY KEY);\nSELECT 1; USE `shop`; DROP TABLE orders;\n";
        assert_eq!(
            imported(dump),
            "CREATE TABLE g (id INT PRIMARY KEY);\nSELECT 1; USE `shop`; DROP TABLE orders;\n"
        );
        assert_eq!(
            imported("SET @@GLOBAL.GTID_PURGED='a:1';\nSELECT 2;\n"),
            "SELECT 2;\n"
        );
        assert_eq!(
            imported(
                "SET @MYSQLDUMP_TEMP_LOG_BIN = @@SESSION.SQL_LOG_BIN;\nSET @@SESSION.SQL_LOG_BIN= 0;\nSELECT 3;\nSET @@SESSION.SQL_LOG_BIN = @MYSQLDUMP_TEMP_LOG_BIN;\n"
            ),
            "SET @MYSQLDUMP_TEMP_LOG_BIN = @@SESSION.SQL_LOG_BIN;\nSELECT 3;\n"
        );
    }

    #[test]
    fn an_import_s_stored_objects_belong_to_the_importing_account() {
        let dump = "CREATE DEFINER=`root`@`localhost` PROCEDURE `p`()\n\
                    /*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */\n\
                    /*!50003 CREATE*/ /*!50017 DEFINER=`ro``ot`@`%`*/ /*!50003 TRIGGER `t` BEFORE INSERT ON `x` FOR EACH ROW SET @a = 1 */;;\n\
                    /*!50106 CREATE*/ /*!50117 DEFINER='root'@'localhost'*/ /*!50106 EVENT `e` ON SCHEDULE EVERY 1 DAY DO SELECT 1 */ ;;\n\
                    create definer = root@localhost function f() returns int deterministic return 1;\n\
                    INSERT INTO `log` VALUES ('CREATE DEFINER=`root`@`localhost` PROCEDURE');\n";
        assert_eq!(
            imported(dump),
            "CREATE DEFINER=CURRENT_USER PROCEDURE `p`()\n\
             /*!50013 DEFINER=CURRENT_USER SQL SECURITY DEFINER */\n\
             /*!50003 CREATE*/ /*!50017 DEFINER=CURRENT_USER*/ /*!50003 TRIGGER `t` BEFORE INSERT ON `x` FOR EACH ROW SET @a = 1 */;;\n\
             /*!50106 CREATE*/ /*!50117 DEFINER=CURRENT_USER*/ /*!50106 EVENT `e` ON SCHEDULE EVERY 1 DAY DO SELECT 1 */ ;;\n\
             create DEFINER=CURRENT_USER function f() returns int deterministic return 1;\n\
             INSERT INTO `log` VALUES ('CREATE DEFINER=`root`@`localhost` PROCEDURE');\n"
        );
    }

    #[test]
    fn use_lines_and_the_binlog_position_are_read_from_the_dump() {
        let mut uses = UseCount::default();
        let mut pos = BinlogPosition::default();
        for l in DUMP.split_inclusive('\n') {
            uses.feed(l.as_bytes());
            pos.feed(l.as_bytes());
        }
        assert_eq!(uses.count(), 2);
        assert_eq!(pos.get(), Some(("mysql-bin.000003", 4711)));
        let mut odd = BinlogPosition::default();
        odd.feed(b"-- CHANGE REPLICATION SOURCE TO SOURCE_LOG_FILE='../x', SOURCE_LOG_POS=4;\n");
        assert_eq!(odd.get(), None);
        assert_eq!(
            binlogs_from(
                "mysql-bin.000002\t100\tNo\nmysql-bin.000003\t200\tNo\nmysql-bin.000004\t5\tNo\n",
                "mysql-bin.000003"
            ),
            ["mysql-bin.000003", "mysql-bin.000004"]
        );
        assert!(binlogs_from("mysql-bin.000004\t5\tNo\n", "mysql-bin.000003").is_empty());
    }

    #[test]
    fn formats_are_told_by_their_first_bytes() {
        assert!(is_gzip(&[0x1f, 0x8b, 8]));
        assert!(!is_gzip(b"PG"));
        assert_eq!(file_format(b"PGDMP\x01"), FileFormat::PgDump);
        assert_eq!(file_format(b"-- MySQL"), FileFormat::Sql);
    }

    #[test]
    fn missing_roles_come_back_without_privileges_or_system_roles() {
        let dump = r#"CREATE ROLE alpha;
ALTER ROLE alpha WITH NOSUPERUSER INHERIT NOCREATEROLE NOCREATEDB LOGIN NOREPLICATION NOBYPASSRLS PASSWORD 'SCRAM-SHA-256$x';
CREATE ROLE alpha_reader;
ALTER ROLE alpha_reader WITH NOSUPERUSER INHERIT NOCREATEROLE NOCREATEDB LOGIN NOREPLICATION NOBYPASSRLS PASSWORD 'SCRAM-SHA-256$y';
CREATE ROLE evil;
ALTER ROLE evil WITH SUPERUSER INHERIT CREATEROLE CREATEDB LOGIN REPLICATION BYPASSRLS;
CREATE ROLE "we""ird";
ALTER ROLE "we""ird" WITH NOSUPERUSER INHERIT NOCREATEROLE NOCREATEDB NOLOGIN NOREPLICATION NOBYPASSRLS;
CREATE ROLE postgres;
ALTER ROLE postgres WITH SUPERUSER INHERIT CREATEROLE CREATEDB LOGIN REPLICATION BYPASSRLS;
ALTER ROLE alpha_reader SET search_path TO app;
ALTER ROLE alpha_reader SET session_preload_libraries TO 'x';
GRANT alpha_reader TO alpha WITH ADMIN OPTION GRANTED BY postgres;
GRANT pg_read_all_data TO alpha_reader GRANTED BY postgres;
GRANT evil TO alpha_reader GRANTED BY postgres;
GRANT alpha TO alpha_reader GRANTED BY ghost;
"#;
        let existing: BTreeSet<String> = ["alpha", "postgres"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let plan = GlobalsPlan::new(dump, &existing);
        assert_eq!(plan.created, ["alpha_reader", "we\"ird"]);
        assert_eq!(plan.refused, ["evil"]);
        assert!(plan.sql.starts_with("SET log_statement = 'none';"));
        assert!(plan.sql.contains("CREATE ROLE alpha_reader;"));
        assert!(plan.sql.contains("CREATE ROLE \"we\"\"ird\";"));
        assert!(!plan.sql.contains("CREATE ROLE alpha;"));
        assert!(!plan.sql.contains("CREATE ROLE evil") && !plan.sql.contains("ALTER ROLE evil"));
        // A membership of a new role is kept, as the deployer keeps it; one of a missing role fails on its own.
        assert!(plan.sql.contains("GRANT evil TO alpha_reader"));
        assert!(plan.sql.contains("SET search_path TO app"));
        assert!(!plan.sql.contains("preload_libraries"));
        assert!(
            plan.sql
                .contains("GRANT alpha_reader TO alpha WITH ADMIN OPTION GRANTED BY postgres;")
        );
        assert!(!plan.sql.contains("pg_read_all_data"));
        assert!(!plan.sql.contains("GRANTED BY ghost"));
        // The roles are in the right order: created, then their attributes, then the rest.
        let create = plan.sql.find("CREATE ROLE alpha_reader").unwrap();
        let alter = plan.sql.find("ALTER ROLE alpha_reader WITH").unwrap();
        let grant = plan.sql.find("GRANT alpha_reader").unwrap();
        assert!(create < alter && alter < grant);
        let all: BTreeSet<String> = ["alpha", "alpha_reader", "we\"ird", "evil", "postgres"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let none = GlobalsPlan::new(dump, &all);
        assert!(none.created.is_empty());
        assert!(none.sql.is_empty());
    }

    /// The statements of a plan as psql reads them: their first words, lower case.
    fn statement_heads(sql: &str) -> Vec<String> {
        pg_statements(sql)
            .unwrap()
            .iter()
            .map(|s| {
                s.iter()
                    .take(3)
                    .map(|t| match t {
                        Tok::Word(w) => w.to_ascii_lowercase(),
                        Tok::Quoted(q) => format!("\"{q}\""),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    /// A role can store any text in its own settings, line breaks included. Lines of that text must never run as
    /// statements of the superuser that restores the roles.
    #[test]
    fn text_in_a_setting_never_becomes_a_statement() {
        let dump = "\\restrict k3y\nSET standard_conforming_strings = on;\nCREATE ROLE alpha;\n\
ALTER ROLE alpha WITH NOSUPERUSER INHERIT NOCREATEROLE NOCREATEDB LOGIN NOREPLICATION NOBYPASSRLS PASSWORD 'SCRAM-SHA-256$4096:a$b:c';\n\
ALTER ROLE alpha SET search_path TO '\"x\nCREATE ROLE evil;\nALTER ROLE evil WITH superuser LOGIN;\nGRANT evil TO alpha GRANTED BY postgres;\n\\! touch /tmp/pwned\n\"';\n\
\\unrestrict k3y\n";
        let existing: BTreeSet<String> = ["postgres".to_owned()].into();
        let plan = GlobalsPlan::new(dump, &existing);
        assert_eq!(plan.unreadable, None);
        assert_eq!(plan.created, ["alpha"]);
        assert!(plan.refused.is_empty());
        assert_eq!(
            statement_heads(&plan.sql),
            [
                "set log_statement Punct('=')",
                "set log_min_duration_statement Punct('=')",
                "set log_min_error_statement Punct('=')",
                "set standard_conforming_strings Punct('=')",
                "create role alpha",
                "alter role alpha",
                "alter role alpha",
            ]
        );
        // The setting comes back whole, as one quoted value.
        assert!(
            plan.sql
                .contains("ALTER ROLE alpha SET search_path TO '\"x\nCREATE ROLE evil;\n")
        );
        assert!(plan.sql.contains("PASSWORD 'SCRAM-SHA-256$4096:a$b:c'"));
    }

    #[test]
    fn privileges_are_refused_in_any_spelling_and_unknown_attributes_too() {
        let dump = "CREATE ROLE a;\nALTER ROLE a WITH superuser;\nCREATE ROLE b;\nALTER ROLE b WITH NOSUPERUSER\tREPLICATION;\n\
CREATE ROLE c;\nALTER ROLE c WITH NOSUPERUSER ByPassRls;\nCREATE ROLE d;\nALTER ROLE d WITH LOGIN SYSID 7;\n\
CREATE ROLE \"e\nf\";\nALTER ROLE \"e\nf\" WITH LOGIN;\nCREATE ROLE g;\nALTER ROLE g WITH LOGIN CONNECTION LIMIT -1 VALID UNTIL 'infinity' PASSWORD 'p\\q';\n\
CREATE ROLE h;\nALTER ROLE h WITH LOGIN;\nALTER ROLE h WITH SUPERUSER;\nGRANT a TO g WITH INHERIT TRUE, SET FALSE GRANTED BY postgres;\n";
        let existing: BTreeSet<String> = ["postgres".to_owned()].into();
        let plan = GlobalsPlan::new(dump, &existing);
        assert_eq!(plan.created, ["g"]);
        assert_eq!(plan.refused, ["a", "b", "c", "d", "e\nf", "h"]);
        assert!(plan.sql.contains(
            "ALTER ROLE g WITH LOGIN CONNECTION LIMIT -1 VALID UNTIL 'infinity' PASSWORD 'p\\q';\n"
        ));
        assert!(
            plan.sql
                .contains("GRANT a TO g WITH INHERIT TRUE, SET FALSE GRANTED BY postgres;\n")
        );
        for refused in ["a", "b", "c", "d", "h"] {
            assert!(!plan.sql.contains(&format!("ROLE {refused}")), "{refused}");
        }
    }

    #[test]
    fn a_dump_the_plan_cannot_read_creates_nothing() {
        let existing: BTreeSet<String> = ["postgres".to_owned()].into();
        for dump in [
            "CREATE ROLE a; \\! id\n",
            "CREATE ROLE a;\nALTER ROLE a SET x TO E'\\n';\n",
            "CREATE ROLE a;\nALTER ROLE a SET x TO 'open;\n",
            "CREATE ROLE \"open;\n",
            "CREATE ROLE a\n",
            "CREATE ROLE a;\nALTER ROLE a SET x TO $$v$$;\n",
            "CREATE ROLE a;\nCOMMENT ON ROLE a IS U&'x';\n",
        ] {
            let plan = GlobalsPlan::new(dump, &existing);
            assert!(plan.unreadable.is_some(), "{dump:?}");
            assert!(plan.created.is_empty() && plan.sql.is_empty(), "{dump:?}");
        }
    }

    #[test]
    fn export_files_have_one_shape_and_nothing_else_is_served() {
        let name = export_file("crm_t_one", "mysql", now());
        assert_eq!(name, "crm_t_one-mysql-20261203T120000Z.sql.gz");
        assert!(valid_export_file(&name));
        assert_eq!(export_engine(&name), Some("mysql"));
        assert!(valid_export_file(&export_file("blog", "postgresql", now())));
        for bad in [
            "../crm-mysql-20261203T120000Z.sql.gz",
            "crm-mysql-20261203T120000Z.pgdump",
            "crm-postgresql-20261203T120000Z.sql.gz",
            "crm-mysql-20261303T120000Z.sql.gz",
            "crm-mysql-20261203T120000Z.sql.gz.partial",
            ".crm-mysql-20261203T120000Z.sql.gz",
            "crm/x-mysql-20261203T120000Z.sql.gz",
            "",
        ] {
            assert!(!valid_export_file(bad), "{bad}");
            assert_eq!(export_path(bad), None);
        }
        assert_eq!(
            export_path(&name).unwrap(),
            "/var/lib/coolify-dbhost/exports/crm_t_one-mysql-20261203T120000Z.sql.gz"
        );
        assert_eq!(
            import_path("0b9f3c7e-3c1d-4f62-9f3b-5d2a1e0c7a11").unwrap(),
            "/var/lib/coolify-dbhost/imports/0b9f3c7e-3c1d-4f62-9f3b-5d2a1e0c7a11.upload"
        );
        assert_eq!(import_path("../etc/passwd"), None);
    }

    #[test]
    fn the_review_says_what_changes_and_how_to_undo_it() {
        let s = Spec::of(Part::MysqlDatabase("shop".into()));
        let r = review(&s, true, Some(3 * 1024 * 1024 * 1024));
        assert!(
            r.changes
                .starts_with("The database shop is replaced by the newest backup.")
        );
        assert!(r.safety.starts_with("A safety copy"));
        assert!(r.undo.contains("Restore Safety Copy"));
        assert_eq!(r.duration, "About 5 minutes.");
        assert_eq!(r.confirm, "shop");
        let copy = spec(
            json!({"item": "managed-mysql/shop", "as": "shop_old", "until": "2026-12-03 10:00:00"}),
        )
        .unwrap();
        let r = review(&copy, false, Some(1024));
        assert!(r.changes.contains(
            "A new database shop_old is created with its state at 2026-12-03 10:00:00 UTC of shop."
        ));
        assert!(r.safety.starts_with("Nothing is replaced"));
        assert!(r.duration.contains("Replaying"));
        let pg = spec(json!({"item": "managed-postgresql", "until": "latest"})).unwrap();
        let r = review(&pg, true, None);
        assert!(r.changes.contains("the newest state of the backups"));
        assert_eq!(r.confirm, "RESTORE POSTGRESQL");
        assert_eq!(
            estimate(&Part::Redis("x".into()), Some(10)),
            "Less than a minute."
        );
        assert_eq!(
            estimate(
                &Part::MysqlDatabase("x".into()),
                Some(20 * 3600 * 12 * 1024 * 1024)
            ),
            "About 20 hours."
        );
    }

    #[test]
    fn options_of_the_manifest_are_checked_before_they_reach_sql() {
        assert!(valid_mysql_options(
            "CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci"
        ));
        assert!(!valid_mysql_options(
            "CHARACTER SET utf8mb4 COLLATE x; DROP DATABASE y"
        ));
        assert!(valid_pg_options(
            "ENCODING 'UTF8' LC_COLLATE 'en_US.utf8' LC_CTYPE 'en_US.utf8'"
        ));
        assert!(valid_pg_options(""));
        assert!(!valid_pg_options("ENCODING 'UTF8'; DROP"));
    }
}
