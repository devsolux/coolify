//! The request protocol between coolify-rs and the agent (ADR 0016, section 5).
//!
//! coolify-rs sends every request through the same fixed script ([`Request::script`]): the agent's `rpc`
//! command with the request as base64 in a quoted heredoc. The agent answers with one JSON line, an
//! [`Answer`]. Nothing from a request ever becomes shell syntax.

use std::collections::BTreeMap;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use crate::jobs::JobRef;
use crate::{PROTOCOL, paths};

/// The heredoc delimiter of the `rpc` script. Base64 cannot contain it.
pub const DELIMITER: &str = "COOLIFY_DBHOST_EOF";

/// The largest request the agent accepts, decoded.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// The largest answer coolify-rs reads.
pub const MAX_ANSWER_BYTES: usize = 8 * 1024 * 1024;

/// Base64 lines of the script are this long, as `base64` writes them.
const LINE: usize = 76;

/// The closed set of requests. Later milestones add to it; nothing else reaches the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// The agent's version, protocol, build hash and architecture.
    AgentInfo,
    /// A job's state and the log lines after an offset.
    JobStatus,
    /// The jobs of the last 14 days.
    JobList,
    /// A job's log lines as they are written, until the job ends.
    JobFollow,
    /// Module 00: checks the server and changes nothing. With `values`, the proposed configuration too.
    Preflight,
    /// The settings, secrets as set or unset, the facts and the capacity plan.
    Settings,
    /// The effect of a change without applying it: problems, the components that run again, the plan.
    SettingsCheck,
    /// The memory and disk budget.
    Capacity,
    /// The port guard and who may reach what.
    Firewall,
    /// The host at a glance.
    Overview,
    /// The certificate of the host's CA, which clients verify the servers with. Public material.
    Ca,
    /// Writes the settings and runs the components they touch.
    SettingsSet,
    /// Runs one setup component again.
    Module,
    /// Opens a published port for sources.
    FirewallAllow,
    /// Closes it again.
    FirewallDeny,
    /// Writes the first settings and runs the setup components in order.
    Enroll,
    /// The projects' databases; with `all`, every database of the server too.
    Databases,
    /// A project's connection details on one engine. They hold its password: never logged, never stored.
    DatabaseShow,
    /// Creates a project's databases.
    DatabaseCreate,
    /// Proves what a project's account may and may not do.
    DatabaseTest,
    /// Gives a project's account a new password; confirmed with the project's name.
    DatabaseRotate,
    /// Opens a project's Redis to given addresses, on a published TLS port.
    DatabaseAllow,
    /// Makes a project's Redis reachable on this server only again.
    DatabaseDeny,
    /// Gives a project's Redis a new memory limit.
    DatabaseResize,
    /// Removes a project's database on one engine after a safety copy; confirmed with the project's name.
    DatabaseDelete,
    /// The backup repositories, their state and their runs.
    Backups,
    /// What one run holds: its manifest.
    BackupShow,
    /// The window of a recovery to a point in time, of PostgreSQL and MySQL.
    Pitr,
    /// Makes a backup now, copies it to S3 and applies the retention.
    BackupRun,
    /// Reads the repositories, test-restores one database and PostgreSQL to a point in time.
    BackupVerify,
    /// Copies the backups of this server to S3.
    BackupSync,
    /// Removes the oldest backups on this server while the disk is too full.
    BackupFreeSpace,
    /// Lets a Redis continue that an interrupted backup froze.
    BackupUnpause,
    /// Records that the user has a copy of the backup key outside the server.
    KeySaved,
    /// Brings back a part of a backup, to a point in time or into a copy, after a safety copy of what it replaces.
    Restore,
    /// Writes one database to a file in the exports directory.
    DatabaseExport,
    /// Loads an uploaded dump into one database of a project, after a safety copy.
    DatabaseImport,
    /// One export file: a JSON line with its size, then its bytes.
    ExportRead,
    /// The health checks: the open problems, when they ran last, whether the maintenance window runs.
    Watchdog,
    /// The maintenance window now: the whole window, the certificates only, or the cleanup only.
    MaintenanceRun,
    /// Sends a test message to the alert receiver.
    AlertTest,
    /// The backups a recovery onto this new server can start from, read with the S3 settings and the key in the
    /// request. Changes nothing.
    RecoverRuns,
    /// Recovers a lost database host onto this new server from its backups.
    Recover,
    /// Runs every setup component with the agent coolify-rs just installed.
    AgentUpdate,
    /// coolify-rs stops managing the host: its containers and data stay; the timers and the agent go if asked.
    Remove,
}

/// How an action answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Answers at once with data.
    Read,
    /// Starts a job and answers with it.
    Write,
    /// Writes one JSON line per event until it ends.
    Stream,
    /// Writes one JSON line, then the bytes of a file.
    Download,
}

impl Action {
    pub const ALL: &[Action] = &[
        Action::AgentInfo,
        Action::JobStatus,
        Action::JobList,
        Action::JobFollow,
        Action::Preflight,
        Action::Settings,
        Action::SettingsCheck,
        Action::Capacity,
        Action::Firewall,
        Action::Overview,
        Action::Ca,
        Action::SettingsSet,
        Action::Module,
        Action::FirewallAllow,
        Action::FirewallDeny,
        Action::Enroll,
        Action::Databases,
        Action::DatabaseShow,
        Action::DatabaseCreate,
        Action::DatabaseTest,
        Action::DatabaseRotate,
        Action::DatabaseAllow,
        Action::DatabaseDeny,
        Action::DatabaseResize,
        Action::DatabaseDelete,
        Action::Backups,
        Action::BackupShow,
        Action::Pitr,
        Action::BackupRun,
        Action::BackupVerify,
        Action::BackupSync,
        Action::BackupFreeSpace,
        Action::BackupUnpause,
        Action::KeySaved,
        Action::Restore,
        Action::DatabaseExport,
        Action::DatabaseImport,
        Action::ExportRead,
        Action::Watchdog,
        Action::MaintenanceRun,
        Action::AlertTest,
        Action::RecoverRuns,
        Action::Recover,
        Action::AgentUpdate,
        Action::Remove,
    ];

    pub fn kind(self) -> Kind {
        match self {
            Action::AgentInfo
            | Action::JobStatus
            | Action::JobList
            | Action::Settings
            | Action::SettingsCheck
            | Action::Capacity
            | Action::Firewall
            | Action::Overview
            | Action::Ca
            | Action::Databases
            | Action::DatabaseShow
            | Action::Backups
            | Action::BackupShow
            | Action::Pitr
            | Action::Watchdog
            | Action::RecoverRuns => Kind::Read,
            Action::JobFollow => Kind::Stream,
            Action::ExportRead => Kind::Download,
            Action::Preflight
            | Action::SettingsSet
            | Action::Module
            | Action::FirewallAllow
            | Action::FirewallDeny
            | Action::Enroll
            | Action::DatabaseCreate
            | Action::DatabaseTest
            | Action::DatabaseRotate
            | Action::DatabaseAllow
            | Action::DatabaseDeny
            | Action::DatabaseResize
            | Action::DatabaseDelete
            | Action::BackupRun
            | Action::BackupVerify
            | Action::BackupSync
            | Action::BackupFreeSpace
            | Action::BackupUnpause
            | Action::KeySaved
            | Action::Restore
            | Action::DatabaseExport
            | Action::DatabaseImport
            | Action::MaintenanceRun
            | Action::AlertTest
            | Action::Recover
            | Action::AgentUpdate
            | Action::Remove => Kind::Write,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Action::AgentInfo => "agent_info",
            Action::JobStatus => "job_status",
            Action::JobList => "job_list",
            Action::JobFollow => "job_follow",
            Action::Preflight => "preflight",
            Action::Settings => "settings",
            Action::SettingsCheck => "settings_check",
            Action::Capacity => "capacity",
            Action::Firewall => "firewall",
            Action::Overview => "overview",
            Action::Ca => "ca",
            Action::SettingsSet => "settings_set",
            Action::Module => "module",
            Action::FirewallAllow => "firewall_allow",
            Action::FirewallDeny => "firewall_deny",
            Action::Enroll => "enroll",
            Action::Databases => "databases",
            Action::DatabaseShow => "database_show",
            Action::DatabaseCreate => "database_create",
            Action::DatabaseTest => "database_test",
            Action::DatabaseRotate => "database_rotate",
            Action::DatabaseAllow => "database_allow",
            Action::DatabaseDeny => "database_deny",
            Action::DatabaseResize => "database_resize",
            Action::DatabaseDelete => "database_delete",
            Action::Backups => "backups",
            Action::BackupShow => "backup_show",
            Action::Pitr => "pitr",
            Action::BackupRun => "backup_run",
            Action::BackupVerify => "backup_verify",
            Action::BackupSync => "backup_sync",
            Action::BackupFreeSpace => "backup_free_space",
            Action::BackupUnpause => "backup_unpause",
            Action::KeySaved => "key_saved",
            Action::Restore => "restore",
            Action::DatabaseExport => "database_export",
            Action::DatabaseImport => "database_import",
            Action::ExportRead => "export_read",
            Action::Watchdog => "watchdog",
            Action::MaintenanceRun => "maintenance_run",
            Action::AlertTest => "alert_test",
            Action::RecoverRuns => "recover_runs",
            Action::Recover => "recover",
            Action::AgentUpdate => "agent_update",
            Action::Remove => "remove",
        }
    }

    /// Whether coolify-rs may send the action to an agent whose build differs from the one it ships: what
    /// it needs to see the agent and its running jobs, and nothing that changes the host.
    pub fn allowed_on_mismatch(self) -> bool {
        matches!(
            self,
            Action::AgentInfo | Action::JobStatus | Action::JobList | Action::JobFollow
        )
    }
}

/// Values a request carries that must not be logged or stored: never in argv, never in a job log.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secrets(BTreeMap<String, Zeroizing<String>>);

impl Secrets {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(|v| v.as_str())
    }

    pub fn insert(&mut self, key: impl Into<String>, value: String) {
        self.0.insert(key.into(), Zeroizing::new(value));
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.keys()).finish()
    }
}

/// One request.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub protocol: String,
    /// A lowercase UUID. A write's job has the same id, so a request sent twice finds its job.
    pub id: String,
    pub action: Action,
    #[serde(default)]
    pub args: Map<String, Value>,
    /// The typed confirmation of a destructive action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    #[serde(default, skip_serializing_if = "Secrets::is_empty")]
    pub secrets: Secrets,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("protocol", &self.protocol)
            .field("id", &self.id)
            .field("action", &self.action)
            .field("args", &self.args)
            .field("confirm", &self.confirm.as_ref().map(|_| "<set>"))
            .field("secrets", &self.secrets)
            .finish()
    }
}

/// A refusal or failure, as the agent answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct AgentError {
    pub code: ErrorCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// A field is missing or not valid.
    Invalid,
    /// The request contradicts the host's state.
    Conflict,
    /// What the request names does not exist.
    NotFound,
    /// A precondition of the action does not hold.
    Refused,
    /// Another job holds what this one needs.
    Busy,
    /// The two sides speak different protocols, or coolify-rs does not ship this build.
    AgentMismatch,
    /// The action ran and failed.
    Failed,
}

impl ErrorCode {
    /// The code as it travels.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Invalid => "invalid",
            ErrorCode::Conflict => "conflict",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Refused => "refused",
            ErrorCode::Busy => "busy",
            ErrorCode::AgentMismatch => "agent_mismatch",
            ErrorCode::Failed => "failed",
        }
    }
}

impl AgentError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            field: None,
            message: message.into(),
        }
    }

    pub fn invalid(field: &str, message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Invalid,
            field: Some(field.to_owned()),
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Failed, message)
    }
}

impl Request {
    pub fn new(id: impl Into<String>, action: Action) -> Self {
        Self {
            protocol: PROTOCOL.to_owned(),
            id: id.into(),
            action,
            args: Map::new(),
            confirm: None,
            secrets: Secrets::default(),
        }
    }

    pub fn arg(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.args.insert(key.to_owned(), value.into());
        self
    }

    /// The script coolify-rs sends: the same fixed command for every request, with the request in a quoted
    /// heredoc as base64.
    pub fn script(&self) -> Result<Zeroizing<String>, serde_json::Error> {
        let json = Zeroizing::new(serde_json::to_vec(self)?);
        let encoded = Zeroizing::new(STANDARD.encode(json.as_slice()));
        let mut script = String::with_capacity(encoded.len() + encoded.len() / LINE + 128);
        script.push_str("exec ");
        script.push_str(paths::AGENT);
        script.push_str(" rpc <<'");
        script.push_str(DELIMITER);
        script.push_str("'\n");
        let mut rest = encoded.as_str();
        while !rest.is_empty() {
            let (line, tail) = rest.split_at(rest.len().min(LINE));
            script.push_str(line);
            script.push('\n');
            rest = tail;
        }
        script.push_str(DELIMITER);
        script.push('\n');
        Ok(Zeroizing::new(script))
    }

    /// What the agent reads from the heredoc: base64, line breaks ignored.
    pub fn decode(text: &str) -> Result<Request, AgentError> {
        let too_large = || AgentError::invalid("request", "The request is too large.");
        if text.len() > (MAX_REQUEST_BYTES / 3 + 1) * 4 + text.len() / LINE + 8 {
            return Err(too_large());
        }
        let compact: Zeroizing<String> =
            Zeroizing::new(text.chars().filter(|c| !c.is_ascii_whitespace()).collect());
        let bytes = Zeroizing::new(
            STANDARD
                .decode(compact.as_bytes())
                .map_err(|_| AgentError::invalid("request", "The request is not base64."))?,
        );
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(too_large());
        }
        let request: Request = serde_json::from_slice(&bytes).map_err(|e| {
            AgentError::invalid("request", format!("The request is not valid: {e}."))
        })?;
        if request.protocol != PROTOCOL {
            return Err(AgentError::new(
                ErrorCode::AgentMismatch,
                format!(
                    "This agent speaks {PROTOCOL}; the request uses {}.",
                    clip(&request.protocol, 64)
                ),
            ));
        }
        if !is_id(&request.id) {
            return Err(AgentError::invalid(
                "id",
                "The request id must be a lowercase UUID.",
            ));
        }
        Ok(request)
    }

    pub fn str_arg(&self, key: &str) -> Result<&str, AgentError> {
        match self.args.get(key) {
            Some(Value::String(s)) => Ok(s),
            Some(_) => Err(AgentError::invalid(key, format!("{key} must be a string."))),
            None => Err(AgentError::invalid(key, format!("{key} is required."))),
        }
    }

    pub fn u64_arg(&self, key: &str) -> Result<Option<u64>, AgentError> {
        match self.args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or_else(|| {
                AgentError::invalid(key, format!("{key} must be a whole number of 0 or more."))
            }),
        }
    }

    /// A list of strings.
    pub fn strings_arg(&self, key: &str) -> Result<Vec<String>, AgentError> {
        match self.args.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| {
                    v.as_str().map(str::to_owned).ok_or_else(|| {
                        AgentError::invalid(key, format!("{key} must be a list of strings."))
                    })
                })
                .collect(),
            Some(_) => Err(AgentError::invalid(
                key,
                format!("{key} must be a list of strings."),
            )),
        }
    }

    pub fn bool_arg(&self, key: &str) -> Result<bool, AgentError> {
        match self.args.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(AgentError::invalid(
                key,
                format!("{key} must be true or false."),
            )),
        }
    }

    /// Whether the typed confirmation is `expected`, compared in constant time as `confirmed()` does.
    pub fn confirmed(&self, expected: &str) -> bool {
        let Some(typed) = self.confirm.as_deref() else {
            return false;
        };
        let (a, b) = (typed.as_bytes(), expected.as_bytes());
        let mut diff = u8::from(a.len() != b.len());
        for i in 0..a.len().max(b.len()) {
            diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
        }
        diff == 0
    }

    /// The `id` argument of a job read: a job id, so it can name a directory.
    pub fn job_arg(&self) -> Result<&str, AgentError> {
        let id = self.str_arg("id")?;
        if is_id(id) {
            Ok(id)
        } else {
            Err(AgentError::invalid(
                "id",
                "The job id must be a lowercase UUID.",
            ))
        }
    }
}

/// A lowercase UUID in its 8-4-4-4-12 form. Job ids name directories and systemd units, so nothing else is
/// accepted.
pub fn is_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).filter(|c| !c.is_control()).collect()
}

/// The agent's answer: one JSON line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AgentError>,
}

/// A successful answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Data(Value),
    Job(JobRef),
}

impl Answer {
    pub fn data(data: Value) -> Self {
        Self {
            ok: true,
            data: Some(data),
            job: None,
            error: None,
        }
    }

    pub fn job(job: JobRef) -> Self {
        Self {
            ok: true,
            data: None,
            job: Some(job),
            error: None,
        }
    }

    pub fn error(error: AgentError) -> Self {
        Self {
            ok: false,
            data: None,
            job: None,
            error: Some(error),
        }
    }

    /// Reads what the `rpc` command printed. The host is untrusted input: the size is capped, and an answer
    /// that is not exactly one of the three shapes is a failure.
    pub fn parse(stdout: &str) -> Result<Reply, AgentError> {
        let text = stdout.trim();
        if text.len() > MAX_ANSWER_BYTES {
            return Err(AgentError::failed("The agent's answer is too large."));
        }
        let answer: Answer = serde_json::from_str(text)
            .map_err(|_| AgentError::failed("The agent's answer is not valid."))?;
        answer.into_reply()
    }

    pub fn into_reply(self) -> Result<Reply, AgentError> {
        match (self.ok, self.data, self.job, self.error) {
            (true, Some(data), None, None) => Ok(Reply::Data(data)),
            (true, None, Some(job), None) => Ok(Reply::Job(job)),
            (false, None, None, Some(error)) => Err(error),
            _ => Err(AgentError::failed("The agent's answer is not valid.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::JobState;

    const ID: &str = "0b9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a";

    #[test]
    fn the_script_is_fixed_and_carries_the_request_as_base64() {
        let request = Request::new(ID, Action::JobStatus)
            .arg("id", ID)
            .arg("offset", 0);
        let script = request.script().unwrap();
        let mut lines = script.lines();
        assert_eq!(
            lines.next(),
            Some("exec /usr/local/lib/coolify-dbhost/coolify-dbhost rpc <<'COOLIFY_DBHOST_EOF'")
        );
        let body: Vec<&str> = lines.collect();
        assert_eq!(body.last(), Some(&DELIMITER));
        for line in &body[..body.len() - 1] {
            assert!(line.len() <= LINE);
            assert!(
                line.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
            );
        }
        let decoded = Request::decode(&body[..body.len() - 1].join("\n")).unwrap();
        assert_eq!(decoded.action, Action::JobStatus);
        assert_eq!(decoded.args, request.args);
    }

    /// Whatever a request holds, the script is the fixed first line, base64 lines, and the delimiter: no byte
    /// of the request reaches the shell as syntax.
    #[test]
    fn no_request_byte_becomes_shell_syntax() {
        let hostile = [
            "'; rm -rf / #",
            "$(reboot)",
            "`id`",
            "COOLIFY_DBHOST_EOF\nreboot",
            "\nCOOLIFY_DBHOST_EOF\n",
            "\u{0}\u{7f}\\'\"",
        ];
        for value in hostile {
            let mut request = Request::new(ID, Action::Preflight).arg("name", value);
            request.confirm = Some(value.to_owned());
            request.secrets.insert("password", value.to_owned());
            let script = request.script().unwrap();
            let lines: Vec<&str> = script.lines().collect();
            assert_eq!(
                lines[0],
                "exec /usr/local/lib/coolify-dbhost/coolify-dbhost rpc <<'COOLIFY_DBHOST_EOF'"
            );
            assert_eq!(lines[lines.len() - 1], DELIMITER);
            assert_eq!(
                lines.iter().filter(|l| **l == DELIMITER).count(),
                1,
                "the delimiter appears once"
            );
            for line in &lines[1..lines.len() - 1] {
                assert!(
                    line.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
                );
            }
            let back = Request::decode(&lines[1..lines.len() - 1].join("\n")).unwrap();
            assert_eq!(back.str_arg("name").unwrap(), value);
            assert_eq!(back.secrets.get("password"), Some(value));
        }
    }

    #[test]
    fn decode_refuses_other_protocols_ids_and_fields() {
        let encode = |v: serde_json::Value| STANDARD.encode(v.to_string());
        let base = serde_json::json!({"protocol": PROTOCOL, "id": ID, "action": "agent_info"});
        assert!(Request::decode(&encode(base.clone())).is_ok());

        let mut other = base.clone();
        other["protocol"] = "coolify-dbhost@0.9.0".into();
        assert_eq!(
            Request::decode(&encode(other)).unwrap_err().code,
            ErrorCode::AgentMismatch
        );

        for bad in ["../../etc", "0B9E3C1A-5D2F-4E8A-9C7B-1F2E3D4C5B6A", ""] {
            let mut v = base.clone();
            v["id"] = bad.into();
            let e = Request::decode(&encode(v)).unwrap_err();
            assert_eq!(e.field.as_deref(), Some("id"));
        }

        let mut unknown = base.clone();
        unknown["shell"] = "id".into();
        assert_eq!(
            Request::decode(&encode(unknown)).unwrap_err().code,
            ErrorCode::Invalid
        );

        let mut action = base;
        action["action"] = "run_shell".into();
        assert_eq!(
            Request::decode(&encode(action)).unwrap_err().code,
            ErrorCode::Invalid
        );

        assert_eq!(
            Request::decode("not base64 !").unwrap_err().code,
            ErrorCode::Invalid
        );
        let huge = "A".repeat(MAX_REQUEST_BYTES * 2);
        assert_eq!(Request::decode(&huge).unwrap_err().code, ErrorCode::Invalid);
    }

    #[test]
    fn secrets_and_confirmations_stay_out_of_debug_output() {
        let mut request = Request::new(ID, Action::Preflight);
        request.confirm = Some("shop".into());
        request.secrets.insert("s3_secret", "hunter2".into());
        let shown = format!("{request:?}");
        assert!(!shown.contains("hunter2"));
        assert!(!shown.contains("\"shop\""));
        assert!(shown.contains("s3_secret"));
    }

    #[test]
    fn answers_have_exactly_one_shape() {
        let data = Answer::data(serde_json::json!({"a": 1}));
        let text = serde_json::to_string(&data).unwrap();
        assert_eq!(text, r#"{"ok":true,"data":{"a":1}}"#);
        assert_eq!(
            Answer::parse(&text).unwrap(),
            Reply::Data(serde_json::json!({"a": 1}))
        );

        let job = Answer::job(JobRef {
            id: ID.into(),
            state: JobState::Queued,
        });
        let text = serde_json::to_string(&job).unwrap();
        assert!(matches!(Answer::parse(&text).unwrap(), Reply::Job(_)));

        let error = Answer::error(AgentError::invalid("name", "The name is taken."));
        let text = serde_json::to_string(&error).unwrap();
        assert_eq!(
            text,
            r#"{"ok":false,"error":{"code":"invalid","field":"name","message":"The name is taken."}}"#
        );
        assert_eq!(
            Answer::parse(&text).unwrap_err().message,
            "The name is taken."
        );

        for bad in [
            r#"{"ok":true}"#,
            r#"{"ok":false,"data":{}}"#,
            r#"{"ok":true,"data":{},"error":{"code":"failed","message":"x"}}"#,
            "<html>",
            "",
        ] {
            assert_eq!(
                Answer::parse(bad).unwrap_err().code,
                ErrorCode::Failed,
                "{bad}"
            );
        }
    }

    #[test]
    fn ids_are_lowercase_uuids() {
        assert!(is_id(ID));
        assert!(!is_id("0b9e3c1a5d2f4e8a9c7b1f2e3d4c5b6a"));
        assert!(!is_id("0b9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6g"));
        assert!(!is_id("0b9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a/"));
    }

    #[test]
    fn a_confirmation_must_match_exactly() {
        let mut r = Request::new(ID, Action::DatabaseRotate);
        assert!(!r.confirmed("shop"));
        r.confirm = Some("shop".into());
        assert!(r.confirmed("shop"));
        assert!(!r.confirmed("shop-eu"));
        assert!(!r.confirmed("sho"));
        r.confirm = Some("Shop".into());
        assert!(!r.confirmed("shop"));
        assert_eq!(Action::DatabaseRotate.kind(), Kind::Write);
        assert_eq!(Action::DatabaseShow.kind(), Kind::Read);
        assert!(Action::ALL.iter().all(|a| !a.as_str().is_empty()));
    }
}
