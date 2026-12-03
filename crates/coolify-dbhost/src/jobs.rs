//! Jobs on the host (ADR 0016, section 7): their states, log lines and the events of `job_follow`.
//!
//! A job keeps `state.json` (a [`JobStatus`]) and `log.jsonl` (one [`LogEntry`] per line) in its directory.
//! Offsets are byte offsets into `log.jsonl`, so a reader resumes exactly where it stopped.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::protocol::Action;

/// Jobs are kept this many days, on the host and in coolify-rs.
pub const RETENTION_DAYS: i64 = 14;

/// The most log bytes one `job_status` answer carries.
pub const CHUNK_MAX: usize = 256 * 1024;

/// A `job_follow` stream writes a heartbeat at least this often, so a reader can tell a quiet job from a
/// dead connection.
pub const HEARTBEAT_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    /// Waiting for a lock another job holds.
    Waiting,
    Running,
    Succeeded,
    Failed,
}

impl JobState {
    pub fn is_final(self) -> bool {
        matches!(self, JobState::Succeeded | JobState::Failed)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Waiting => "waiting",
            JobState::Running => "running",
            JobState::Succeeded => "succeeded",
            JobState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => JobState::Queued,
            "waiting" => JobState::Waiting,
            "running" => JobState::Running,
            "succeeded" => JobState::Succeeded,
            "failed" => JobState::Failed,
            _ => return None,
        })
    }
}

/// What a write answers with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRef {
    pub id: String,
    pub state: JobState,
}

/// How far a job is, where the deployer knows the count (modules, backup parts, databases).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub done: u32,
    pub total: u32,
}

/// `state.json` of a job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobStatus {
    pub id: String,
    pub action: Action,
    pub state: JobState,
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub progress: Option<Progress>,
    /// What the job leaves for the next step: the safety copy of a restore, the file of an export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

impl JobStatus {
    pub fn queued(id: impl Into<String>, action: Action, now: DateTime<Utc>) -> Self {
        Self {
            id: id.into(),
            action,
            state: JobState::Queued,
            exit_code: None,
            created_at: now,
            started_at: None,
            finished_at: None,
            progress: None,
            result: None,
        }
    }

    pub fn as_ref(&self) -> JobRef {
        JobRef {
            id: self.id.clone(),
            state: self.state,
        }
    }

    /// Whether the job is past its retention at `now`.
    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        now - self.created_at > chrono::Duration::days(RETENTION_DAYS)
    }
}

/// The level of a log line: the deployer's `log_step`, `log_ok`, `log_info`, `log_warn` and `log_error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Step,
    Ok,
    Info,
    Warn,
    Error,
}

impl Level {
    /// The name in `log.jsonl` and in coolify-rs's records.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Step => "step",
            Level::Ok => "ok",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "step" => Level::Step,
            "ok" => Level::Ok,
            "info" => Level::Info,
            "warn" => Level::Warn,
            "error" => Level::Error,
            _ => return None,
        })
    }

    /// The word the deployer's `_log` prints; a step has none.
    pub fn label(self) -> &'static str {
        match self {
            Level::Step => "==>",
            Level::Ok => "OK",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// One line of `log.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub ts: DateTime<Utc>,
    pub level: Level,
    /// The deployer's `DD_COMPONENT`: `preflight`, `mysql`, `backup`, ...
    pub component: String,
    pub msg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
}

/// The answer of `job_status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobChunk {
    pub status: JobStatus,
    pub lines: Vec<LogEntry>,
    /// Where the next read starts.
    pub next_offset: u64,
}

/// One line of a `job_follow` stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum FollowEvent {
    /// A log line; `offset` is where the line after it starts.
    Log { offset: u64, entry: LogEntry },
    /// The job's state: when it changes, and at least every [`HEARTBEAT_SECS`] while nothing else is written,
    /// so a reader can tell a quiet job from a dead connection.
    Heartbeat { state: JobState },
    /// The job ended. Its last lines came before this event.
    End { status: JobStatus },
}

/// The complete lines of `log` after byte `offset`, at most [`CHUNK_MAX`] bytes of them (but always at least
/// one whole line, however long). A line still being written, without its line break, is left for the next
/// read; a line that is not a [`LogEntry`] is skipped. Returns the lines and the offset after the last one
/// read.
pub fn read_lines(log: &[u8], offset: u64) -> (Vec<LogEntry>, u64) {
    let (entries, next) = read_entries(log, offset);
    (entries.into_iter().map(|(_, entry)| entry).collect(), next)
}

/// [`read_lines`], with the offset after each line.
pub fn read_entries(log: &[u8], offset: u64) -> (Vec<(u64, LogEntry)>, u64) {
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(log.len());
    let mut pos = start;
    let mut lines = Vec::new();
    while let Some(end) = log[pos..].iter().position(|b| *b == b'\n') {
        let line = &log[pos..pos + end];
        if pos > start && pos + end - start > CHUNK_MAX {
            break;
        }
        pos += end + 1;
        if let Ok(entry) = serde_json::from_slice::<LogEntry>(line) {
            lines.push((pos as u64, entry));
        }
    }
    (lines, pos as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(msg: &str) -> LogEntry {
        LogEntry {
            ts: DateTime::from_timestamp(1_764_633_600, 0).unwrap_or_default(),
            level: Level::Ok,
            component: "preflight".into(),
            msg: msg.into(),
            progress: None,
        }
    }

    fn line(msg: &str) -> Vec<u8> {
        let mut v = serde_json::to_vec(&entry(msg)).unwrap();
        v.push(b'\n');
        v
    }

    #[test]
    fn reads_complete_lines_from_an_offset() {
        let mut log = line("one");
        let after_one = log.len() as u64;
        log.extend(line("two"));
        let partial = br#"{"ts":"2026-12-02T00:00:00Z","lev"#;
        log.extend(partial);
        let (lines, next) = read_lines(&log, 0);
        assert_eq!(
            lines.iter().map(|l| l.msg.as_str()).collect::<Vec<_>>(),
            ["one", "two"]
        );
        assert_eq!(next, (log.len() - partial.len()) as u64);
        let (lines, again) = read_lines(&log, after_one);
        assert_eq!(lines.len(), 1);
        assert_eq!(again, next);
        let (lines, same) = read_lines(&log, next);
        assert!(lines.is_empty());
        assert_eq!(same, next);
        let (lines, end) = read_lines(&log, u64::MAX);
        assert!(lines.is_empty());
        assert_eq!(end, log.len() as u64);
    }

    #[test]
    fn a_chunk_stops_near_its_limit_but_never_before_one_line() {
        let big = "x".repeat(CHUNK_MAX);
        let mut log = line(&big);
        log.extend(line("next"));
        let (lines, next) = read_lines(&log, 0);
        assert_eq!(lines.len(), 1);
        let (rest, _) = read_lines(&log, next);
        assert_eq!(rest[0].msg, "next");
    }

    #[test]
    fn lines_that_are_not_entries_are_skipped() {
        let mut log = b"garbage\n".to_vec();
        log.extend(line("kept"));
        let (lines, next) = read_lines(&log, 0);
        assert_eq!(lines.len(), 1);
        assert_eq!(next, log.len() as u64);
    }

    #[test]
    fn follow_events_are_tagged() {
        let e = FollowEvent::Heartbeat {
            state: JobState::Running,
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"event":"heartbeat","state":"running"}"#
        );
    }

    #[test]
    fn names_match_the_serialized_form() {
        for level in [
            Level::Step,
            Level::Ok,
            Level::Info,
            Level::Warn,
            Level::Error,
        ] {
            assert_eq!(
                serde_json::to_value(level).unwrap(),
                serde_json::Value::from(level.as_str())
            );
            assert_eq!(Level::parse(level.as_str()), Some(level));
        }
        for state in [
            JobState::Queued,
            JobState::Waiting,
            JobState::Running,
            JobState::Succeeded,
            JobState::Failed,
        ] {
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::Value::from(state.as_str())
            );
            assert_eq!(JobState::parse(state.as_str()), Some(state));
        }
    }

    #[test]
    fn retention_is_fourteen_days() {
        let now = Utc::now();
        let job = JobStatus::queued("x", Action::Preflight, now - chrono::Duration::days(15));
        assert!(job.expired(now));
        assert!(!JobStatus::queued("x", Action::Preflight, now).expired(now));
    }
}
