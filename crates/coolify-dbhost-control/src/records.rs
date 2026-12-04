//! coolify-rs's record of each task (ADR 0016, section 7): the job row, its log lines and the audit trail.
//!
//! A job has the id of the job on the host. coolify-rs writes the lines of its own part (installing the agent)
//! and then the lines it reads from the host, in order; `host_offset` is the byte offset in the host's log
//! after the last line copied, so following resumes there after a dropped connection or a restart.

use chrono::{DateTime, Utc};
use coolify_db::Db;
use coolify_dbhost::jobs::{JobState, JobStatus, LogEntry, Progress, RETENTION_DAYS};
use serde::Serialize;
use serde_json::Value;
use sqlx::Row as _;
use sqlx::postgres::PgRow;

/// A task as the Activity page shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Job {
    pub id: String,
    #[serde(skip)]
    pub server_id: i64,
    #[serde(skip)]
    pub team_id: i64,
    #[serde(skip)]
    pub user_id: Option<i64>,
    pub action: String,
    /// The arguments, never secrets.
    pub summary: Value,
    pub state: JobState,
    pub exit_code: Option<i32>,
    pub progress: Option<Progress>,
    /// What the host's job reported when it ended: the undo of a restore, the file of an export.
    pub result: Option<Value>,
    #[serde(skip)]
    pub host_offset: i64,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// One log line of a task.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Line {
    pub seq: i32,
    pub ts: DateTime<Utc>,
    pub level: coolify_dbhost::jobs::Level,
    pub component: String,
    pub msg: String,
}

/// A new task.
#[derive(Debug, Clone)]
pub struct NewJob<'a> {
    pub id: &'a str,
    pub server_id: i64,
    pub team_id: i64,
    pub user_id: Option<i64>,
    pub action: &'a str,
    pub summary: Value,
}

const COLUMNS: &str = "id, server_id, team_id, user_id, action, summary, state, exit_code, progress, \
                       result, host_offset, created_at, started_at, finished_at";

fn decode_err(what: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("coolify_rs_dbhosts: unknown {what}").into())
}

fn job(row: &PgRow) -> Result<Job, sqlx::Error> {
    let state: String = row.try_get("state")?;
    let progress: Option<Value> = row.try_get("progress")?;
    Ok(Job {
        id: row.try_get("id")?,
        server_id: row.try_get("server_id")?,
        team_id: row.try_get("team_id")?,
        user_id: row.try_get("user_id")?,
        action: row.try_get("action")?,
        summary: row.try_get("summary")?,
        state: JobState::parse(&state).ok_or_else(|| decode_err("job state"))?,
        exit_code: row.try_get("exit_code")?,
        progress: progress.and_then(|p| serde_json::from_value(p).ok()),
        result: row.try_get("result")?,
        host_offset: row.try_get("host_offset")?,
        created_at: row.try_get("created_at")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
    })
}

pub async fn insert(db: &Db, new: &NewJob<'_>) -> Result<Job, sqlx::Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO coolify_rs_dbhosts.jobs (id, server_id, team_id, user_id, action, summary, state) \
         VALUES ($1, $2, $3, $4, $5, $6, 'queued') RETURNING {COLUMNS}"
    )))
    .bind(new.id)
    .bind(new.server_id)
    .bind(new.team_id)
    .bind(new.user_id)
    .bind(new.action)
    .bind(&new.summary)
    .fetch_one(db.pool())
    .await?;
    job(&row)
}

pub async fn find(db: &Db, id: &str) -> Result<Option<Job>, sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM coolify_rs_dbhosts.jobs WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(db.pool())
    .await?
    .as_ref()
    .map(job)
    .transpose()
}

/// Which tasks the Activity page lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Only tasks in one of these states; every state when empty.
    pub states: Vec<JobState>,
    /// Only tasks of this action.
    pub action: Option<String>,
}

/// A server's tasks, newest first, and how many there are.
pub async fn list(
    db: &Db,
    server_id: i64,
    page: i64,
    per_page: i64,
) -> Result<(Vec<Job>, i64), sqlx::Error> {
    list_filtered(db, server_id, &Filter::default(), page, per_page).await
}

/// A server's tasks that pass `filter`, newest first, and how many there are.
pub async fn list_filtered(
    db: &Db,
    server_id: i64,
    filter: &Filter,
    page: i64,
    per_page: i64,
) -> Result<(Vec<Job>, i64), sqlx::Error> {
    const WHERE: &str = "server_id = $1 AND (cardinality($2::text[]) = 0 OR state = ANY($2)) \
                         AND ($3::text IS NULL OR action = $3)";
    let states: Vec<&str> = filter.states.iter().map(|s| s.as_str()).collect();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM coolify_rs_dbhosts.jobs WHERE {WHERE} \
         ORDER BY created_at DESC, id LIMIT $4 OFFSET $5"
    )))
    .bind(server_id)
    .bind(&states)
    .bind(&filter.action)
    .bind(per_page)
    .bind(page.saturating_sub(1).saturating_mul(per_page))
    .fetch_all(db.pool())
    .await?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM coolify_rs_dbhosts.jobs WHERE {WHERE}"
    )))
    .bind(server_id)
    .bind(&states)
    .bind(&filter.action)
    .fetch_one(db.pool())
    .await?;
    Ok((rows.iter().map(job).collect::<Result<_, _>>()?, total))
}

/// The actions of a server's tasks, for the Activity page's filter.
pub async fn actions(db: &Db, server_id: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT action FROM coolify_rs_dbhosts.jobs WHERE server_id = $1 ORDER BY action",
    )
    .bind(server_id)
    .fetch_all(db.pool())
    .await
}

/// Every task that has not ended, oldest first.
pub async fn unfinished(db: &Db) -> Result<Vec<Job>, sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM coolify_rs_dbhosts.jobs \
         WHERE state NOT IN ('succeeded', 'failed') ORDER BY created_at, id"
    )))
    .fetch_all(db.pool())
    .await?
    .iter()
    .map(job)
    .collect()
}

/// How many of a server's tasks have not ended.
pub async fn unfinished_count(db: &Db, server_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM coolify_rs_dbhosts.jobs \
         WHERE server_id = $1 AND state NOT IN ('succeeded', 'failed')",
    )
    .bind(server_id)
    .fetch_one(db.pool())
    .await
}

/// Moves a task that has not ended to `state`; an ended task stays as it is.
pub async fn set_state(db: &Db, id: &str, state: JobState) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE coolify_rs_dbhosts.jobs SET state = $2, \
         started_at = CASE WHEN $2 IN ('running', 'waiting') THEN COALESCE(started_at, now()) ELSE started_at END, \
         finished_at = CASE WHEN $2 IN ('succeeded', 'failed') THEN now() ELSE finished_at END \
         WHERE id = $1 AND state NOT IN ('succeeded', 'failed')",
    )
    .bind(id)
    .bind(state.as_str())
    .execute(db.pool())
    .await?;
    Ok(())
}

/// Records the host's final status of a task.
pub async fn finish(db: &Db, status: &JobStatus) -> Result<(), sqlx::Error> {
    let progress = status
        .progress
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| sqlx::Error::Encode(e.into()))?;
    sqlx::query(
        "UPDATE coolify_rs_dbhosts.jobs SET state = $2, exit_code = $3, \
         progress = COALESCE($4, progress), \
         started_at = COALESCE(started_at, $5), finished_at = COALESCE($6, now()), result = $7 \
         WHERE id = $1 AND state NOT IN ('succeeded', 'failed')",
    )
    .bind(&status.id)
    .bind(status.state.as_str())
    .bind(status.exit_code)
    .bind(progress)
    .bind(status.started_at)
    .bind(status.finished_at)
    .bind(&status.result)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// How much coolify-rs keeps of one task's log. The host is untrusted input, so a log it sends cannot grow without
/// end; the host keeps the whole log of a task for its retention. A restore of a large server, or a backup check,
/// writes a few thousand lines of at most a few hundred bytes each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogLimits {
    /// Lines, coolify-rs's own included.
    pub lines: i64,
    /// Bytes of their messages and components.
    pub bytes: i64,
}

impl Default for LogLimits {
    fn default() -> Self {
        Self {
            lines: 100_000,
            bytes: 16 * 1024 * 1024,
        }
    }
}

/// The longest message of a host's line that coolify-rs keeps, in bytes; a longer one is cut.
pub const MAX_LINE_BYTES: usize = 4096;
/// The longest component of a host's line that coolify-rs keeps, in bytes.
pub const MAX_COMPONENT_BYTES: usize = 64;
/// The component of the lines coolify-rs writes itself.
pub const OWN_COMPONENT: &str = "agent";
/// The last line coolify-rs keeps of a log that reached its [`LogLimits`].
pub const LOG_CUT: &str = "The log is cut here: it is longer than coolify-rs keeps of one task. The task goes on, and \
     the server keeps its whole log in /var/lib/coolify-dbhost/jobs.";

/// How much of a task's log is stored, and whether it was cut.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogSize {
    pub lines: i64,
    pub bytes: i64,
    pub cut: bool,
}

/// What `entry` may be stored as: NUL characters, which a text column refuses, are replaced, and the message and the
/// component are cut at a character boundary.
fn clip_entry(mut entry: LogEntry) -> LogEntry {
    entry.msg = clip(&entry.msg, MAX_LINE_BYTES);
    entry.component = clip(&entry.component, MAX_COMPONENT_BYTES);
    entry
}

fn clip(s: &str, max: usize) -> String {
    const MORE: &str = "…";
    let s = s.replace('\0', "\u{fffd}");
    if s.len() <= max {
        return s;
    }
    let mut end = max.saturating_sub(MORE.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{MORE}", &s[..end])
}

fn bytes_of(entry: &LogEntry) -> i64 {
    i64::try_from(entry.msg.len() + entry.component.len()).unwrap_or(i64::MAX)
}

/// Decides which of the host's lines a task's log keeps, within its [`LogLimits`]: each line clipped, and once the
/// next line would pass a limit, the line [`LOG_CUT`] in its place and nothing after it. Room for that line is kept.
#[derive(Debug, Clone)]
pub struct LogBudget {
    limits: LogLimits,
    size: LogSize,
}

impl LogBudget {
    /// The budget of a log that already holds `size`.
    pub fn new(limits: LogLimits, size: LogSize) -> Self {
        Self { limits, size }
    }

    /// What to store for the host's `entry`, if anything.
    pub fn admit(&mut self, entry: LogEntry) -> Option<LogEntry> {
        if self.size.cut {
            return None;
        }
        let entry = clip_entry(entry);
        let cut = LogEntry {
            ts: entry.ts,
            level: coolify_dbhost::jobs::Level::Warn,
            component: OWN_COMPONENT.to_owned(),
            msg: LOG_CUT.to_owned(),
            progress: entry.progress,
        };
        let (bytes, room) = (bytes_of(&entry), bytes_of(&cut));
        if self.size.lines.saturating_add(2) > self.limits.lines
            || self.size.bytes.saturating_add(bytes).saturating_add(room) > self.limits.bytes
        {
            self.size = LogSize {
                lines: self.size.lines.saturating_add(1),
                bytes: self.size.bytes.saturating_add(room),
                cut: true,
            };
            return Some(cut);
        }
        self.size.lines = self.size.lines.saturating_add(1);
        self.size.bytes = self.size.bytes.saturating_add(bytes);
        Some(entry)
    }
}

/// How much of a task's log is stored.
pub async fn log_size(db: &Db, id: &str) -> Result<LogSize, sqlx::Error> {
    let row = sqlx::query(
        "SELECT COALESCE(max(seq), 0)::bigint AS lines, \
         COALESCE(sum(octet_length(msg) + octet_length(component)), 0)::bigint AS bytes, \
         COALESCE(bool_or(component = $2 AND msg = $3), false) AS cut \
         FROM coolify_rs_dbhosts.job_lines WHERE job_id = $1",
    )
    .bind(id)
    .bind(OWN_COMPONENT)
    .bind(LOG_CUT)
    .fetch_one(db.pool())
    .await?;
    Ok(LogSize {
        lines: row.try_get("lines")?,
        bytes: row.try_get("bytes")?,
        cut: row.try_get("cut")?,
    })
}

/// Moves on in the host's log past lines a cut log does not keep, with the newest progress among them.
pub async fn skip(
    db: &Db,
    id: &str,
    host_offset: u64,
    progress: Option<Progress>,
) -> Result<(), sqlx::Error> {
    let progress = progress
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| sqlx::Error::Encode(e.into()))?;
    sqlx::query(
        "UPDATE coolify_rs_dbhosts.jobs SET host_offset = $2, progress = COALESCE($3, progress) WHERE id = $1",
    )
    .bind(id)
    .bind(i64::try_from(host_offset).unwrap_or(i64::MAX))
    .bind(progress)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// Appends lines to a task's log in one transaction. `host_offset` is where the host's log continues after
/// them, for lines read from the host.
pub async fn append(
    db: &Db,
    id: &str,
    entries: &[LogEntry],
    host_offset: Option<u64>,
) -> Result<(), sqlx::Error> {
    let mut tx = db.pool().begin().await?;
    let mut seq: i32 = sqlx::query_scalar(
        "SELECT COALESCE(max(seq), 0) FROM coolify_rs_dbhosts.job_lines WHERE job_id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    for entry in entries {
        seq += 1;
        sqlx::query(
            "INSERT INTO coolify_rs_dbhosts.job_lines (job_id, seq, ts, level, component, msg) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(seq)
        .bind(entry.ts)
        .bind(entry.level.as_str())
        .bind(&entry.component)
        .bind(&entry.msg)
        .execute(&mut *tx)
        .await?;
    }
    let progress = entries
        .iter()
        .rev()
        .find_map(|e| e.progress)
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| sqlx::Error::Encode(e.into()))?;
    let offset = host_offset.map(|o| i64::try_from(o).unwrap_or(i64::MAX));
    sqlx::query(
        "UPDATE coolify_rs_dbhosts.jobs SET host_offset = COALESCE($2, host_offset), \
         progress = COALESCE($3, progress) WHERE id = $1",
    )
    .bind(id)
    .bind(offset)
    .bind(progress)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// At most `limit` lines after line `after`.
pub async fn lines(db: &Db, id: &str, after: i32, limit: i64) -> Result<Vec<Line>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT seq, ts, level, component, msg FROM coolify_rs_dbhosts.job_lines \
         WHERE job_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
    )
    .bind(id)
    .bind(after)
    .bind(limit)
    .fetch_all(db.pool())
    .await?;
    rows.iter()
        .map(|row| {
            let level: String = row.try_get("level")?;
            Ok(Line {
                seq: row.try_get("seq")?,
                ts: row.try_get("ts")?,
                level: coolify_dbhost::jobs::Level::parse(&level)
                    .ok_or_else(|| decode_err("log level"))?,
                component: row.try_get("component")?,
                msg: row.try_get("msg")?,
            })
        })
        .collect()
}

/// Deletes the tasks past their retention, as the host does.
pub async fn delete_expired(db: &Db, now: DateTime<Utc>) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM coolify_rs_dbhosts.jobs WHERE created_at < $1")
            .bind(now - chrono::Duration::days(RETENTION_DAYS))
            .execute(db.pool())
            .await?
            .rows_affected(),
    )
}

/// Who did something, for the audit trail.
#[derive(Debug, Clone, Default)]
pub struct Actor {
    pub team_id: i64,
    pub user_id: Option<i64>,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

pub async fn audit(
    db: &Db,
    actor: &Actor,
    server_id: i64,
    action: &str,
    target: &str,
    outcome: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO coolify_rs_dbhosts.audit \
         (server_id, team_id, user_id, action, target, outcome, ip, user_agent) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(server_id)
    .bind(actor.team_id)
    .bind(actor.user_id)
    .bind(action)
    .bind(target)
    .bind(outcome)
    .bind(&actor.ip)
    .bind(&actor.user_agent)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// An enrolled database host.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Host {
    pub uuid: String,
    #[serde(skip)]
    pub server_id: i64,
    pub state: String,
    pub engines: Value,
    /// The SHA-256 of the agent coolify-rs installed last; `None` before it installed one.
    #[serde(skip)]
    pub agent_sha256: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const HOST_COLUMNS: &str = "uuid, server_id, state, engines, agent_sha256, created_at, updated_at";

fn host(row: &PgRow) -> Result<Host, sqlx::Error> {
    Ok(Host {
        uuid: row.try_get("uuid")?,
        server_id: row.try_get("server_id")?,
        state: row.try_get("state")?,
        engines: row.try_get("engines")?,
        agent_sha256: row.try_get("agent_sha256")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// A team's database hosts, oldest first.
pub async fn hosts(db: &Db, team_id: i64) -> Result<Vec<Host>, sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {HOST_COLUMNS} FROM coolify_rs_dbhosts.hosts WHERE team_id = $1 ORDER BY created_at, id"
    )))
    .bind(team_id)
    .fetch_all(db.pool())
    .await?
    .iter()
    .map(host)
    .collect()
}

/// Every team's hosts in one of `states`, oldest first.
pub async fn hosts_in(db: &Db, states: &[&str]) -> Result<Vec<Host>, sqlx::Error> {
    let states: Vec<String> = states.iter().map(|s| (*s).to_owned()).collect();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {HOST_COLUMNS} FROM coolify_rs_dbhosts.hosts WHERE state = ANY($1) ORDER BY created_at, id"
    )))
    .bind(&states)
    .fetch_all(db.pool())
    .await?
    .iter()
    .map(host)
    .collect()
}

/// The database host on a server.
pub async fn host_for_server(db: &Db, server_id: i64) -> Result<Option<Host>, sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {HOST_COLUMNS} FROM coolify_rs_dbhosts.hosts WHERE server_id = $1"
    )))
    .bind(server_id)
    .fetch_optional(db.pool())
    .await?
    .as_ref()
    .map(host)
    .transpose()
}

/// The states of a database host.
pub mod host_state {
    /// Enrollment started and has not succeeded.
    pub const ENROLLING: &str = "enrolling";
    pub const READY: &str = "ready";
    /// coolify-rs cannot reach the host; the host itself keeps working.
    pub const DEGRADED: &str = "degraded";
    /// Enrollment or recovery failed. Either starts over.
    pub const ERROR: &str = "error";
    /// A recovery onto this server started and has not succeeded.
    pub const RECOVERING: &str = "recovering";
    /// The agent on the host is not the build this coolify-rs ships: only "Update Agent" and the task views work.
    pub const AGENT_MISMATCH: &str = "agent_mismatch";
    /// "Update Agent" is running.
    pub const UPDATING: &str = "updating";
    /// The removal is running; when it succeeds the host is gone from coolify-rs.
    pub const REMOVING: &str = "removing";
}

/// Starts the recovery of a lost host onto a server: a new host, or one whose enrollment or recovery failed. `None`
/// when the server is a database host in any other state.
pub async fn begin_recovery(
    db: &Db,
    uuid: &str,
    server_id: i64,
    team_id: i64,
    user_id: Option<i64>,
) -> Result<Option<Host>, sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state, engines, enrolled_by) \
         VALUES ($1, $2, $3, 'recovering', '{{}}', $4) \
         ON CONFLICT (server_id) DO UPDATE SET state = 'recovering', enrolled_by = EXCLUDED.enrolled_by, \
         updated_at = now() \
         WHERE coolify_rs_dbhosts.hosts.state = 'error' AND coolify_rs_dbhosts.hosts.team_id = EXCLUDED.team_id \
         RETURNING {HOST_COLUMNS}"
    )))
    .bind(uuid)
    .bind(server_id)
    .bind(team_id)
    .bind(user_id)
    .fetch_optional(db.pool())
    .await?
    .as_ref()
    .map(host)
    .transpose()
}

/// Forgets the server's host and what coolify-rs read from it: the end of a removal. The tasks stay until they expire,
/// and the audit log stays.
pub async fn forget_host(db: &Db, server_id: i64) -> Result<(), sqlx::Error> {
    let mut tx = db.pool().begin().await?;
    sqlx::query("DELETE FROM coolify_rs_dbhosts.observations WHERE server_id = $1")
        .bind(server_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM coolify_rs_dbhosts.hosts WHERE server_id = $1")
        .bind(server_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Starts the enrollment of a server: a new host, or one whose enrollment failed. `None` when the server is a
/// database host in any other state, which a check and an insert in one statement decide.
pub async fn begin_enrollment(
    db: &Db,
    uuid: &str,
    server_id: i64,
    team_id: i64,
    user_id: Option<i64>,
    engines: &Value,
) -> Result<Option<Host>, sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state, engines, enrolled_by) \
         VALUES ($1, $2, $3, 'enrolling', $4, $5) \
         ON CONFLICT (server_id) DO UPDATE SET state = 'enrolling', engines = EXCLUDED.engines, \
         enrolled_by = EXCLUDED.enrolled_by, updated_at = now() \
         WHERE coolify_rs_dbhosts.hosts.state = 'error' AND coolify_rs_dbhosts.hosts.team_id = EXCLUDED.team_id \
         RETURNING {HOST_COLUMNS}"
    )))
    .bind(uuid)
    .bind(server_id)
    .bind(team_id)
    .bind(engines)
    .bind(user_id)
    .fetch_optional(db.pool())
    .await?
    .as_ref()
    .map(host)
    .transpose()
}

/// Moves the server's host from one of `from` to `to`; returns whether it moved.
pub async fn move_host(
    db: &Db,
    server_id: i64,
    from: &[&str],
    to: &str,
) -> Result<bool, sqlx::Error> {
    let from: Vec<String> = from.iter().map(|s| (*s).to_owned()).collect();
    Ok(sqlx::query(
        "UPDATE coolify_rs_dbhosts.hosts SET state = $3, updated_at = now() \
         WHERE server_id = $1 AND state = ANY($2)",
    )
    .bind(server_id)
    .bind(&from)
    .bind(to)
    .execute(db.pool())
    .await?
    .rows_affected()
        > 0)
}

/// Records the SHA-256 of the agent installed on the server's host.
pub async fn set_agent(db: &Db, server_id: i64, sha256: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE coolify_rs_dbhosts.hosts SET agent_sha256 = $2, updated_at = now() WHERE server_id = $1",
    )
    .bind(server_id)
    .bind(sha256)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// What coolify-rs last read from a host, and when.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Observation {
    pub payload: Option<Value>,
    pub error: Option<String>,
    pub observed_at: DateTime<Utc>,
}

/// Replaces an observation with what was read now.
pub async fn observe(
    db: &Db,
    server_id: i64,
    kind: &str,
    payload: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO coolify_rs_dbhosts.observations (server_id, kind, payload, error, observed_at) \
         VALUES ($1, $2, $3, NULL, now()) \
         ON CONFLICT (server_id, kind) DO UPDATE SET payload = EXCLUDED.payload, error = NULL, \
         observed_at = EXCLUDED.observed_at",
    )
    .bind(server_id)
    .bind(kind)
    .bind(payload)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// Records why a read failed, keeping the last payload and its time.
pub async fn observe_error(
    db: &Db,
    server_id: i64,
    kind: &str,
    error: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO coolify_rs_dbhosts.observations (server_id, kind, payload, error, observed_at) \
         VALUES ($1, $2, NULL, $3, now()) \
         ON CONFLICT (server_id, kind) DO UPDATE SET error = EXCLUDED.error",
    )
    .bind(server_id)
    .bind(kind)
    .bind(error)
    .execute(db.pool())
    .await?;
    Ok(())
}

pub async fn observation(
    db: &Db,
    server_id: i64,
    kind: &str,
) -> Result<Option<Observation>, sqlx::Error> {
    sqlx::query(
        "SELECT payload, error, observed_at FROM coolify_rs_dbhosts.observations \
         WHERE server_id = $1 AND kind = $2",
    )
    .bind(server_id)
    .bind(kind)
    .fetch_optional(db.pool())
    .await?
    .map(|row| {
        Ok(Observation {
            payload: row.try_get("payload")?,
            error: row.try_get("error")?,
            observed_at: row.try_get("observed_at")?,
        })
    })
    .transpose()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use coolify_dbhost::jobs::Level;

    fn line(msg: &str) -> LogEntry {
        LogEntry {
            ts: Utc::now(),
            level: Level::Info,
            component: "restore".into(),
            msg: msg.into(),
            progress: None,
        }
    }

    #[test]
    fn a_line_is_clipped_at_a_character_boundary_and_keeps_no_nul() {
        let long = format!("{}é{}", "a".repeat(MAX_LINE_BYTES - 3), "b".repeat(100));
        let kept = clip_entry(line(&long)).msg;
        assert!(kept.len() <= MAX_LINE_BYTES, "{}", kept.len());
        assert!(kept.ends_with('…'));
        assert!(long.starts_with(kept.trim_end_matches('…')));
        assert_eq!(clip_entry(line("a\0b")).msg, "a\u{fffd}b");
        assert_eq!(clip_entry(line("short")).msg, "short");
        let mut wide = line("x");
        wide.component = "c".repeat(1000);
        assert_eq!(clip_entry(wide).component.len(), MAX_COMPONENT_BYTES);
    }

    #[test]
    fn a_log_past_its_lines_ends_with_one_line_saying_it_was_cut() {
        let limits = LogLimits {
            lines: 5,
            bytes: 1 << 20,
        };
        let mut budget = LogBudget::new(limits, LogSize::default());
        let kept: Vec<String> = (0..20)
            .filter_map(|i| budget.admit(line(&format!("line {i}"))))
            .map(|e| e.msg)
            .collect();
        assert_eq!(kept, ["line 0", "line 1", "line 2", "line 3", LOG_CUT]);
        // A log that was cut before stays cut: after a restart nothing more is stored.
        let mut again = LogBudget::new(
            limits,
            LogSize {
                lines: 2,
                bytes: 10,
                cut: true,
            },
        );
        assert!(again.admit(line("more")).is_none());
    }

    #[test]
    fn a_log_past_its_bytes_keeps_the_newest_progress_on_the_cut_line() {
        let limits = LogLimits {
            lines: 1000,
            bytes: 2 * (MAX_LINE_BYTES as i64) + 500,
        };
        let mut budget = LogBudget::new(limits, LogSize::default());
        let mut stored = Vec::new();
        for i in 0..10u32 {
            let mut e = line(&"z".repeat(100_000));
            e.progress = Some(Progress { done: i, total: 10 });
            if let Some(kept) = budget.admit(e) {
                stored.push(kept);
            }
        }
        // Each line clipped to 4 KiB: two fit with room for the cut line, the third is replaced by it.
        assert_eq!(stored.len(), 3);
        assert!(stored[..2].iter().all(|e| e.msg.len() <= MAX_LINE_BYTES));
        let cut = &stored[2];
        assert_eq!(
            (cut.level, cut.component.as_str(), cut.msg.as_str()),
            (Level::Warn, OWN_COMPONENT, LOG_CUT)
        );
        assert_eq!(cut.progress, Some(Progress { done: 2, total: 10 }));
        let total: i64 = stored.iter().map(bytes_of).sum();
        assert!(total <= limits.bytes, "{total}");
    }
}
