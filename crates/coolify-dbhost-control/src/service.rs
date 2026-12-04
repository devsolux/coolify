//! Tasks on database hosts (ADR 0016, sections 7 and 8).
//!
//! A task has a part in coolify-rs (connecting, installing the agent) and a part on the host (the agent's
//! job). The host is the source of truth: coolify-rs copies the job's lines and state while it follows the
//! job, resumes from the stored offset after a dropped connection, and after a restart follows every task
//! that had not ended. A task the host does not know ended with coolify-rs, before it reached the host.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use coolify_db::Db;
use coolify_dbhost::VERSION;
use coolify_dbhost::jobs::{FollowEvent, JobState, Level, LogEntry, Progress};
use coolify_dbhost::protocol::{Action, AgentError, Answer, ErrorCode, Reply, Request, Secrets};
use coolify_remote::{HostKeyCheck, Target};
use rand::Rng as _;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::AsyncBufReadExt as _;

use crate::agent::{self, CallError};
use crate::bundle::Bundle;
use crate::records::{self, Actor, Job, LogBudget, LogLimits, NewJob, host_state};
use crate::transport::{BoxFuture, Output, Transport};

/// How coolify-rs reaches a server: [`Target`]s built the way every other command on it builds them.
pub trait Targets: Send + Sync {
    fn target(&self, server_id: i64) -> BoxFuture<'_, Result<Target, String>>;
}

/// A server runs at most this many tasks that have not ended; the host's locks run them one after another.
pub const MAX_UNFINISHED: i64 = 10;
/// A `job_follow` line longer than this is not one the agent wrote.
const MAX_EVENT_BYTES: usize = 1024 * 1024;
/// Lines past a log's limits between two saves of where the host's log is.
const SKIPPED_PER_SAVE: u32 = 1000;
const COMPONENT: &str = records::OWN_COMPONENT;

pub const STOPPED_UNFINISHED: &str = "The task stopped without finishing.";

/// The observation the poller keeps fresh, and the Overview page reads.
pub const OVERVIEW: &str = "overview";

/// Why a host whose agent is not a build of this coolify-rs refuses everything but its tasks, an update and a removal.
pub const AGENT_MISMATCH: &str = "The agent on this server is not the build this coolify-rs ships. Update it with Update Agent on the Overview.";

/// The waits of following, shortened in tests.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// No event for this long means the connection is gone: the agent writes a heartbeat every 15 s.
    pub read_timeout: Duration,
    /// The first wait before reconnecting; it doubles up to `max_backoff`.
    pub backoff: Duration,
    pub max_backoff: Duration,
    /// Connection failures in a row before coolify-rs stops following until someone looks at the task.
    pub max_failures: u32,
    /// While a task may change SSH or the firewall, coolify-rs connects again this often, so the host's lockout
    /// guard sees that it still can.
    pub ping: Duration,
    /// How often the poller reads the overview of every host that is set up.
    pub poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            read_timeout: Duration::from_secs(45),
            backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            max_failures: 12,
            ping: Duration::from_secs(20),
            poll: Duration::from_secs(60),
        }
    }
}

/// Why a task could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("{0}")]
    Unavailable(String),
    #[error(
        "{MAX_UNFINISHED} tasks are already waiting for this server. Start this one when they have finished."
    )]
    Busy,
    /// The server is not in a state for this task.
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// A task to start on a server: the agent's request without its id, which is the task's.
#[derive(Clone)]
pub struct Task {
    pub action: Action,
    pub args: Map<String, Value>,
    pub secrets: Secrets,
    /// What the user typed to confirm a change that cannot be undone. The agent compares it again.
    pub confirm: Option<String>,
    /// What the Activity page shows of the arguments: never a secret.
    pub summary: Value,
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task")
            .field("action", &self.action)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl Task {
    pub fn new(action: Action) -> Self {
        Self {
            action,
            args: Map::new(),
            secrets: Secrets::default(),
            confirm: None,
            summary: Value::Object(Map::new()),
        }
    }

    /// Tasks that install the agent of this coolify-rs first: the server check, a setup, a recovery, an update and a
    /// removal, which a host with an outdated agent must still be able to run.
    fn installs_agent(&self) -> bool {
        matches!(
            self.action,
            Action::Preflight
                | Action::Enroll
                | Action::Recover
                | Action::AgentUpdate
                | Action::Remove
        )
    }
}

/// Tasks that may change SSH or the firewall: coolify-rs keeps connecting while they run.
fn pings(action: &str) -> bool {
    matches!(
        action,
        "enroll" | "module" | "settings_set" | "recover" | "agent_update"
    )
}

/// A read, or the last one coolify-rs has when the host cannot be reached.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Observed {
    pub data: Value,
    pub observed_at: DateTime<Utc>,
    /// Read now. Otherwise this is the last read, and `error` says why there is no newer one.
    pub live: bool,
    pub error: Option<String>,
}

fn op(action: Action) -> &'static str {
    match action {
        Action::AgentInfo => "dbhost.agent_info",
        Action::Settings => "dbhost.settings",
        Action::SettingsCheck => "dbhost.settings_check",
        Action::Capacity => "dbhost.capacity",
        Action::Firewall => "dbhost.firewall",
        Action::Overview => "dbhost.overview",
        Action::Ca => "dbhost.ca",
        Action::Preflight => "dbhost.preflight",
        Action::Databases => "dbhost.databases",
        Action::DatabaseShow => "dbhost.database_show",
        Action::Backups => "dbhost.backups",
        Action::BackupShow => "dbhost.backup_show",
        Action::Pitr => "dbhost.pitr",
        Action::Watchdog => "dbhost.watchdog",
        Action::RecoverRuns => "dbhost.recover_runs",
        _ => "dbhost.write",
    }
}

/// Database hosts in coolify-rs: one per process, shared by the API and the background tasks.
#[derive(Clone)]
pub struct DbHosts(Arc<Inner>);

struct Inner {
    db: Db,
    transport: Arc<dyn Transport>,
    bundle: Result<Bundle, String>,
    targets: OnceLock<Arc<dyn Targets>>,
    /// Tasks that a task of this process is working on: started here, or being followed.
    active: Mutex<HashSet<String>>,
    timing: Timing,
    limits: LogLimits,
}

impl std::fmt::Debug for DbHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbHosts")
            .field("bundle", &self.0.bundle)
            .finish_non_exhaustive()
    }
}

/// Removes a task from the active set when the work on it ends, however it ends.
struct Hold {
    hosts: DbHosts,
    id: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Ok(mut active) = self.hosts.0.active.lock() {
            active.remove(&self.id);
        }
    }
}

/// A lowercase UUID v4: the id of a task, and of each request.
pub fn new_id() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Database hosts connect only with a pinned host key that is enforced, and only as root.
pub fn strict(mut target: Target) -> Result<Target, String> {
    if target.user != "root" {
        return Err(
            "A database host is managed as root, and this server's SSH user is not root.".into(),
        );
    }
    match &mut target.host_key {
        HostKeyCheck::Off => Err(
            "This server's SSH host key is not pinned, so coolify-rs does not connect to it as a database host. \
             Validate the server, and keep host key checking on."
                .into(),
        ),
        HostKeyCheck::Pinned { enforce, .. } => {
            *enforce = true;
            Ok(target)
        }
    }
}

fn entry(level: Level, msg: impl Into<String>) -> LogEntry {
    LogEntry {
        ts: Utc::now(),
        level,
        component: COMPONENT.into(),
        msg: msg.into(),
        progress: None,
    }
}

/// How one `job_follow` stream ended.
enum Followed {
    /// The job ended, and its last lines are copied.
    Ended,
    /// The host has no such job.
    Unknown,
    /// The stream ended or went quiet; follow again from the stored offset.
    Dropped,
}

impl DbHosts {
    pub fn new(db: Db, transport: Arc<dyn Transport>, bundle: Result<Bundle, String>) -> Self {
        Self::with_timing(db, transport, bundle, Timing::default())
    }

    pub fn with_timing(
        db: Db,
        transport: Arc<dyn Transport>,
        bundle: Result<Bundle, String>,
        timing: Timing,
    ) -> Self {
        Self::with_limits(db, transport, bundle, timing, LogLimits::default())
    }

    /// With other limits of a task's log, smaller in tests.
    pub fn with_limits(
        db: Db,
        transport: Arc<dyn Transport>,
        bundle: Result<Bundle, String>,
        timing: Timing,
        limits: LogLimits,
    ) -> Self {
        Self(Arc::new(Inner {
            db,
            transport,
            bundle,
            targets: OnceLock::new(),
            active: Mutex::new(HashSet::new()),
            timing,
            limits,
        }))
    }

    /// Sets how servers are reached; the API sets it once its job runner exists.
    pub fn set_targets(&self, targets: Arc<dyn Targets>) {
        let _ = self.0.targets.set(targets);
    }

    pub fn db(&self) -> &Db {
        &self.0.db
    }

    /// The agent builds, or why there are none.
    pub fn bundle(&self) -> Result<&Bundle, &str> {
        self.0.bundle.as_ref().map_err(String::as_str)
    }

    /// Whether the agent coolify-rs installed on `host` is a build it ships. Without builds there is nothing to compare
    /// with and nothing to update to, and a host coolify-rs never installed an agent on has none to compare: both count
    /// as current.
    pub fn agent_current(&self, host: &records::Host) -> bool {
        match (self.bundle(), host.agent_sha256.as_deref()) {
            (Ok(bundle), Some(sha256)) => bundle.ships(sha256),
            _ => true,
        }
    }

    /// The host with its state brought in line with its agent: a set-up host whose agent is outdated waits for Update
    /// Agent, and one whose agent is current again is ready.
    pub async fn check_agent(&self, mut host: records::Host) -> Result<records::Host, sqlx::Error> {
        let current = self.agent_current(&host);
        let to = if !current
            && [host_state::READY, host_state::DEGRADED].contains(&host.state.as_str())
        {
            host_state::AGENT_MISMATCH
        } else if current && host.state == host_state::AGENT_MISMATCH {
            host_state::READY
        } else {
            return Ok(host);
        };
        if records::move_host(self.db(), host.server_id, &[host.state.as_str()], to).await? {
            host.state = to.to_owned();
        }
        Ok(host)
    }

    /// Refuses what a host with an outdated agent may not do.
    async fn refuse_on_mismatch(&self, server_id: i64, action: Action) -> Result<(), CallError> {
        if action.allowed_on_mismatch() {
            return Ok(());
        }
        let host = records::host_for_server(self.db(), server_id)
            .await
            .map_err(|e| {
                CallError::Transport(format!("coolify-rs could not read the host: {e}"))
            })?;
        match host {
            Some(h) if h.state != host_state::ERROR && !self.agent_current(&h) => Err(
                CallError::Agent(AgentError::new(ErrorCode::AgentMismatch, AGENT_MISMATCH)),
            ),
            _ => Ok(()),
        }
    }

    async fn target(&self, server_id: i64) -> Result<Target, String> {
        let targets = self
            .0
            .targets
            .get()
            .ok_or("coolify-rs is still starting. Try again in a moment.")?;
        strict(targets.target(server_id).await?)
    }

    /// Marks the task as worked on here; `None` when a task of this process already is.
    fn hold(&self, id: &str) -> Option<Hold> {
        let mut active = self.0.active.lock().ok()?;
        active.insert(id.to_owned()).then(|| Hold {
            hosts: self.clone(),
            id: id.to_owned(),
        })
    }

    /// Forgets the server's host without reaching the server: for a server that is gone, or whose setup failed and is
    /// not to be tried again. Nothing on the server changes. Not while a task changes the host; the audit log keeps who
    /// did it.
    pub async fn forget(&self, actor: &Actor, server_id: i64) -> Result<(), StartError> {
        let db = self.db();
        let Some(host) = records::host_for_server(db, server_id).await? else {
            return Ok(());
        };
        let settled = [
            host_state::READY,
            host_state::DEGRADED,
            host_state::AGENT_MISMATCH,
            host_state::ERROR,
        ];
        if !settled.contains(&host.state.as_str()) {
            return Err(StartError::Conflict(
                "A task is changing this database host. Wait until it has ended.".into(),
            ));
        }
        records::audit(db, actor, server_id, "forget", &host.uuid, "ok").await?;
        records::forget_host(db, server_id).await?;
        Ok(())
    }

    /// Starts preflight on a server: installs or updates the agent, then runs the platform checks on the host.
    /// Answers with the task at once; the work goes on in the background.
    pub async fn start_preflight(&self, actor: &Actor, server_id: i64) -> Result<Job, StartError> {
        self.start(actor, server_id, Task::new(Action::Preflight))
            .await
    }

    /// Starts a task on a server and answers with it at once; the work goes on in the background. Enrollment
    /// also starts the host, which the end of the task makes ready or marks as failed.
    pub async fn start(
        &self,
        actor: &Actor,
        server_id: i64,
        task: Task,
    ) -> Result<Job, StartError> {
        let db = self.db();
        if let Err(reason) = self.bundle() {
            return Err(StartError::Unavailable(format!(
                "This coolify-rs has no agent builds to install ({reason})."
            )));
        }
        records::delete_expired(db, Utc::now()).await?;
        if records::unfinished_count(db, server_id).await? >= MAX_UNFINISHED {
            return Err(StartError::Busy);
        }
        if let Some(host) = records::host_for_server(db, server_id).await?
            && host.state != host_state::ERROR
            && !self.agent_current(&host)
            && !matches!(task.action, Action::AgentUpdate | Action::Remove)
        {
            return Err(StartError::Conflict(AGENT_MISMATCH.into()));
        }
        let set_up = [
            host_state::READY,
            host_state::DEGRADED,
            host_state::AGENT_MISMATCH,
        ];
        // Each of these moves the host into its own state first, so that only one of them runs.
        let refusal = match task.action {
            Action::Recover => records::begin_recovery(db, &new_id(), server_id, actor.team_id, actor.user_id)
                .await?
                .is_none()
                .then_some("This server is already a database host. Recover onto a new server."),
            Action::AgentUpdate => (!records::move_host(db, server_id, &set_up, host_state::UPDATING).await?)
                .then_some(
                    "The agent can be updated on a database host that is set up, and not while it is being updated or removed.",
                ),
            Action::Remove => (!records::move_host(db, server_id, &set_up, host_state::REMOVING).await?)
                .then_some(
                    "A database host can be removed once it is set up, and not while it is being updated or removed.",
                ),
            _ => None,
        };
        if let Some(message) = refusal {
            return Err(StartError::Conflict(message.into()));
        }
        if task.action == Action::Enroll {
            let values = task.args.get("values");
            let on = |key: &str| {
                values
                    .and_then(|v| v.get(key))
                    .map(|v| {
                        v.as_str()
                            .map_or(v.as_bool() == Some(true), |s| s == "true")
                    })
                    .unwrap_or(true)
            };
            let engines = serde_json::json!({
                "mysql": on("MANAGED_MYSQL_ENABLED"),
                "postgresql": on("MANAGED_POSTGRES_ENABLED"),
            });
            if records::begin_enrollment(
                db,
                &new_id(),
                server_id,
                actor.team_id,
                actor.user_id,
                &engines,
            )
            .await?
            .is_none()
            {
                return Err(StartError::Conflict(
                    "This server is already a database host.".into(),
                ));
            }
        }
        let id = new_id();
        let inserted = records::insert(
            db,
            &NewJob {
                id: &id,
                server_id,
                team_id: actor.team_id,
                user_id: actor.user_id,
                action: task.action.as_str(),
                summary: task.summary.clone(),
            },
        )
        .await;
        let job = match inserted {
            Ok(job) => job,
            Err(e) => {
                let undo = match task.action {
                    Action::Enroll => Some((host_state::ENROLLING, host_state::ERROR)),
                    Action::Recover => Some((host_state::RECOVERING, host_state::ERROR)),
                    Action::AgentUpdate => Some((host_state::UPDATING, host_state::READY)),
                    Action::Remove => Some((host_state::REMOVING, host_state::READY)),
                    _ => None,
                };
                if let Some((from, to)) = undo {
                    let _ = records::move_host(db, server_id, &[from], to).await;
                }
                return Err(e.into());
            }
        };
        records::audit(db, actor, server_id, task.action.as_str(), &id, "started").await?;
        if let Some(hold) = self.hold(&id) {
            let hosts = self.clone();
            let job = job.clone();
            tokio::spawn(async move {
                hosts.run_task(&job, task).await;
                drop(hold);
            });
        }
        Ok(job)
    }

    async fn log(&self, id: &str, level: Level, msg: impl Into<String>) {
        if let Err(e) = records::append(self.db(), id, &[entry(level, msg)], None).await {
            tracing::warn!(job = id, error = %e, "database hosts: a task line could not be saved");
        }
    }

    async fn fail(&self, id: &str, msg: &str) {
        self.log(id, Level::Error, msg).await;
        if let Err(e) = records::set_state(self.db(), id, JobState::Failed).await {
            tracing::warn!(job = id, error = %e, "database hosts: a task could not be marked failed");
        }
    }

    async fn run_task(&self, job: &Job, task: Task) {
        if let Err(msg) = self.send(job, task).await {
            self.fail(&job.id, &msg).await;
            self.ended(&job.id).await;
            return;
        }
        self.follow(&job.id).await;
    }

    /// What the end of a task changes in coolify-rs: an enrollment or a recovery makes its host ready or marks it
    /// failed; an update makes it ready; a removal forgets it, and deletes the agent when it was asked to.
    async fn ended(&self, id: &str) {
        let job = match records::find(self.db(), id).await {
            Ok(Some(job)) if job.state.is_final() => job,
            _ => return,
        };
        let succeeded = job.state == JobState::Succeeded;
        let action = Action::ALL
            .iter()
            .copied()
            .find(|a| a.as_str() == job.action);
        let moved = match action {
            Some(Action::Enroll) => Some((
                host_state::ENROLLING,
                if succeeded {
                    host_state::READY
                } else {
                    host_state::ERROR
                },
            )),
            Some(Action::Recover) => Some((
                host_state::RECOVERING,
                if succeeded {
                    host_state::READY
                } else {
                    host_state::ERROR
                },
            )),
            // The next read finds out whether the agent is current: an update that failed after the new agent was
            // installed leaves a host that works and whose task says what failed.
            Some(Action::AgentUpdate) => Some((host_state::UPDATING, host_state::READY)),
            Some(Action::Remove) if !succeeded => Some((host_state::REMOVING, host_state::READY)),
            Some(Action::Remove) => {
                if job.result.as_ref().and_then(|r| r.get("delete_agent"))
                    == Some(&Value::Bool(true))
                {
                    self.uninstall(&job).await;
                }
                if let Err(e) = records::forget_host(self.db(), job.server_id).await {
                    tracing::warn!(job = id, error = %e, "database hosts: a removed host could not be forgotten");
                }
                None
            }
            _ => None,
        };
        if let Some((from, to)) = moved
            && let Err(e) = records::move_host(self.db(), job.server_id, &[from], to).await
        {
            tracing::warn!(job = id, error = %e, "database hosts: a host's state could not be saved");
        }
    }

    /// Deletes the agent from the server once the removal's job ended: the job could not delete the program it runs in
    /// while coolify-rs still had to read its end.
    async fn uninstall(&self, job: &Job) {
        let done = match self.target(job.server_id).await {
            Ok(target) => self
                .0
                .transport
                .run(
                    &target,
                    &agent::uninstall_script(),
                    "dbhost.agent.uninstall",
                    agent::WRITE_TIMEOUT,
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Err(e) => Err(e),
        };
        match done {
            Ok(()) => {
                self.log(
                    &job.id,
                    Level::Ok,
                    "coolify-rs deleted the agent from the server",
                )
                .await
            }
            Err(e) => {
                self.log(
                    &job.id,
                    Level::Warn,
                    format!(
                        "the agent could not be deleted ({e}); delete {} on the server",
                        coolify_dbhost::paths::AGENT
                    ),
                )
                .await;
            }
        }
    }

    /// coolify-rs's part of a task, up to the job on the host: the agent, then the request.
    async fn send(&self, job: &Job, task: Task) -> Result<(), String> {
        let db = self.db();
        records::set_state(db, &job.id, JobState::Running)
            .await
            .map_err(|e| e.to_string())?;
        self.log(&job.id, Level::Step, "Agent").await;
        let target = self.target(job.server_id).await?;
        let bundle = self.bundle().map_err(str::to_owned)?;
        let transport = self.0.transport.as_ref();
        let installed = agent::probe(transport, &target)
            .await
            .map_err(|e| e.to_string())?;
        let Some(build) = bundle.build(&installed.arch) else {
            return Err(format!(
                "unsupported architecture {}; the agent is built for x86_64 and aarch64",
                installed.arch
            ));
        };
        if installed.sha256.as_deref() == Some(build.sha256.as_str()) {
            self.log(
                &job.id,
                Level::Ok,
                format!("coolify-dbhost {VERSION} is installed"),
            )
            .await;
        } else if task.installs_agent() {
            let verb = if installed.sha256.is_some() {
                "updating"
            } else {
                "installing"
            };
            self.log(
                &job.id,
                Level::Info,
                format!("{verb} coolify-dbhost {VERSION} ({})", build.arch),
            )
            .await;
            agent::install(transport, &target, build)
                .await
                .map_err(|e| e.to_string())?;
            self.log(
                &job.id,
                Level::Ok,
                format!("coolify-dbhost {VERSION} installed"),
            )
            .await;
        } else {
            return Err(AGENT_MISMATCH.into());
        }
        let info = agent::call(
            transport,
            &target,
            &Request::new(new_id(), Action::AgentInfo),
            op(Action::AgentInfo),
            agent::READ_TIMEOUT,
        )
        .await
        .map_err(|e| e.to_string())?;
        let Reply::Data(info) = info else {
            return Err("The agent's answer is not valid.".into());
        };
        agent::check_info(&info, build)?;
        if task.installs_agent() {
            records::set_agent(db, job.server_id, &build.sha256)
                .await
                .map_err(|e| e.to_string())?;
        }

        let mut request = Request::new(job.id.clone(), task.action);
        request.args = task.args;
        request.secrets = task.secrets;
        request.confirm = task.confirm;
        let reply = match agent::call(
            transport,
            &target,
            &request,
            op(task.action),
            agent::WRITE_TIMEOUT,
        )
        .await
        {
            Ok(reply) => reply,
            Err(CallError::Agent(e)) => {
                // coolify-rs checked the request with the same rules: one of the two sides has a bug.
                tracing::error!(
                    job = %job.id,
                    action = task.action.as_str(),
                    field = ?e.field,
                    "database hosts: the agent refused a request coolify-rs accepted"
                );
                return Err(e.message);
            }
            Err(e) => return Err(e.to_string()),
        };
        let Reply::Job(host_job) = reply else {
            return Err("The agent's answer is not valid.".into());
        };
        if host_job.id != job.id {
            return Err("The agent answered for another task.".into());
        }
        if !host_job.state.is_final() {
            records::set_state(db, &job.id, host_job.state)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// One read from the server's agent.
    pub async fn read(&self, server_id: i64, request: &Request) -> Result<Value, CallError> {
        self.refuse_on_mismatch(server_id, request.action).await?;
        let target = self.target(server_id).await.map_err(CallError::Transport)?;
        match agent::call(
            self.0.transport.as_ref(),
            &target,
            request,
            op(request.action),
            match request.action {
                Action::Backups | Action::BackupShow | Action::Pitr => agent::BACKUP_READ_TIMEOUT,
                Action::RecoverRuns => agent::RECOVER_READ_TIMEOUT,
                _ => agent::READ_TIMEOUT,
            },
        )
        .await?
        {
            Reply::Data(v) => Ok(v),
            Reply::Job(_) => Err(CallError::Transport(
                "The agent's answer is not valid.".into(),
            )),
        }
    }

    /// Copies the dump of an import to the server, into the imports directory under a new id, which the import
    /// task names (`upload`). The import removes the file however it ends; so does a refusal.
    pub async fn upload_import(&self, server_id: i64, local: &Path) -> Result<String, CallError> {
        let target = self.target(server_id).await.map_err(CallError::Transport)?;
        let id = new_id();
        let remote = coolify_dbhost::restore::import_path(&id)
            .ok_or_else(|| CallError::Transport("No name for the uploaded file.".into()))?;
        let t = self.0.transport.as_ref();
        t.run(
            &target,
            &agent::imports_dir_script(),
            "dbhost.import.prepare",
            agent::WRITE_TIMEOUT,
        )
        .await?;
        t.upload(&target, local, &remote).await?;
        Ok(id)
    }

    /// Streams an export from the server: its size and its bytes. `file` is checked here and again by the agent.
    pub async fn download_export(
        &self,
        server_id: i64,
        file: &str,
    ) -> Result<(u64, Output), CallError> {
        if !coolify_dbhost::restore::valid_export_file(file) {
            return Err(CallError::Agent(AgentError::new(
                ErrorCode::NotFound,
                "There is no such export.",
            )));
        }
        let target = self.target(server_id).await.map_err(CallError::Transport)?;
        let mut request = Request::new(new_id(), Action::ExportRead);
        request
            .args
            .insert("file".into(), Value::String(file.to_owned()));
        agent::download(self.0.transport.as_ref(), &target, &request).await
    }

    /// A read that is kept as the host's observation of `kind`. When the host cannot be reached, the last one
    /// answers with its age, and a ready host becomes degraded until a read succeeds again.
    pub async fn observe(
        &self,
        server_id: i64,
        kind: &str,
        request: &Request,
    ) -> Result<Observed, CallError> {
        let db = self.db();
        let saved = |e: sqlx::Error| {
            CallError::Transport(format!("coolify-rs could not save the answer: {e}"))
        };
        match self.read(server_id, request).await {
            Ok(data) => {
                records::observe(db, server_id, kind, &data)
                    .await
                    .map_err(saved)?;
                // A read that works with any agent says nothing about whether this one is current.
                let from: &[&str] = if request.action.allowed_on_mismatch() {
                    &[host_state::DEGRADED]
                } else {
                    &[host_state::DEGRADED, host_state::AGENT_MISMATCH]
                };
                records::move_host(db, server_id, from, host_state::READY)
                    .await
                    .map_err(saved)?;
                Ok(Observed {
                    data,
                    observed_at: Utc::now(),
                    live: true,
                    error: None,
                })
            }
            Err(CallError::Transport(e)) => {
                records::observe_error(db, server_id, kind, &e)
                    .await
                    .map_err(saved)?;
                records::move_host(db, server_id, &[host_state::READY], host_state::DEGRADED)
                    .await
                    .map_err(saved)?;
                match records::observation(db, server_id, kind)
                    .await
                    .map_err(saved)?
                {
                    Some(records::Observation {
                        payload: Some(data),
                        observed_at,
                        ..
                    }) => Ok(Observed {
                        data,
                        observed_at,
                        live: false,
                        error: Some(e),
                    }),
                    _ => Err(CallError::Transport(e)),
                }
            }
            // The page still shows what was read last, beside "Update Agent".
            Err(CallError::Agent(e)) if e.code == ErrorCode::AgentMismatch => {
                records::move_host(
                    db,
                    server_id,
                    &[host_state::READY, host_state::DEGRADED],
                    host_state::AGENT_MISMATCH,
                )
                .await
                .map_err(saved)?;
                match records::observation(db, server_id, kind)
                    .await
                    .map_err(saved)?
                {
                    Some(records::Observation {
                        payload: Some(data),
                        observed_at,
                        ..
                    }) => Ok(Observed {
                        data,
                        observed_at,
                        live: false,
                        error: Some(e.message),
                    }),
                    _ => Err(CallError::Agent(e)),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// While a task that may change SSH or the firewall runs, connects to the server again every so often.
    fn ping(&self, server_id: i64) -> tokio::task::JoinHandle<()> {
        let hosts = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(hosts.0.timing.ping).await;
                let _ = hosts
                    .read(server_id, &Request::new(new_id(), Action::AgentInfo))
                    .await;
            }
        })
    }

    /// Follows a task that has not ended unless a task of this process already works on it. The Activity page
    /// calls this as it polls, so following starts again after coolify-rs gave up on an unreachable host.
    pub fn ensure_following(&self, job: &Job) {
        if job.state.is_final() {
            return;
        }
        if let Some(hold) = self.hold(&job.id) {
            let hosts = self.clone();
            let id = job.id.clone();
            tokio::spawn(async move {
                hosts.follow(&id).await;
                drop(hold);
            });
        }
    }

    /// Reads the overview of every host that is set up, all at once, and keeps it as the host's observation: the
    /// list of hosts and the pages show a read at most a minute old, and a host coolify-rs cannot reach becomes
    /// degraded without anyone opening its page. Deletes the tasks past their retention too. Returns how many hosts
    /// it read.
    pub async fn poll_once(&self) -> Result<usize, sqlx::Error> {
        records::delete_expired(self.db(), Utc::now()).await?;
        let hosts =
            records::hosts_in(self.db(), &[host_state::READY, host_state::DEGRADED]).await?;
        let mut reads = tokio::task::JoinSet::new();
        for host in &hosts {
            let me = self.clone();
            let server_id = host.server_id;
            reads.spawn(async move {
                let request = Request::new(new_id(), Action::Overview);
                if let Err(e) = me.observe(server_id, OVERVIEW, &request).await {
                    tracing::debug!(target: "dbhost", server_id, error = %e, "the overview could not be read");
                }
            });
        }
        while reads.join_next().await.is_some() {}
        Ok(hosts.len())
    }

    /// Starts the poller: [`DbHosts::poll_once`] every [`Timing::poll`], for as long as coolify-rs runs. It is not one
    /// of Coolify's scheduled jobs, so upstream's scheduler tables get no rows.
    pub fn spawn_poller(&self) -> tokio::task::JoinHandle<()> {
        let hosts = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(hosts.0.timing.poll).await;
                if let Err(e) = hosts.poll_once().await {
                    tracing::warn!(target: "dbhost", error = %e, "database hosts: the poller could not read the hosts");
                }
            }
        })
    }

    /// After a start: follows every task that had not ended, and deletes the ones past their retention.
    pub async fn reconcile(&self) -> Result<usize, sqlx::Error> {
        records::delete_expired(self.db(), Utc::now()).await?;
        let jobs = records::unfinished(self.db()).await?;
        for job in &jobs {
            self.ensure_following(job);
        }
        Ok(jobs.len())
    }

    /// Copies the host's job into the record until it ends, reconnecting when the stream drops; then applies
    /// what its end changes.
    async fn follow(&self, id: &str) {
        let pinger = match records::find(self.db(), id).await {
            Ok(Some(job)) if pings(&job.action) && !job.state.is_final() => {
                Some(self.ping(job.server_id))
            }
            _ => None,
        };
        self.copy_until_end(id).await;
        if let Some(p) = pinger {
            p.abort();
        }
        self.ended(id).await;
    }

    async fn copy_until_end(&self, id: &str) {
        let timing = self.0.timing;
        let mut failures: u32 = 0;
        loop {
            let job = match records::find(self.db(), id).await {
                Ok(Some(job)) if !job.state.is_final() => job,
                Ok(_) => return,
                Err(e) => {
                    tracing::warn!(job = id, error = %e, "database hosts: a task could not be read");
                    return;
                }
            };
            match self.follow_once(&job).await {
                Ok(Followed::Ended) => return,
                Ok(Followed::Unknown) => {
                    self.fail(id, STOPPED_UNFINISHED).await;
                    return;
                }
                Ok(Followed::Dropped) => failures = 0,
                Err(e) => {
                    failures += 1;
                    if failures >= timing.max_failures {
                        tracing::warn!(
                            job = id,
                            error = %e,
                            "database hosts: stopped following a task; it resumes when the task is opened"
                        );
                        return;
                    }
                }
            }
            let wait = timing
                .backoff
                .saturating_mul(2u32.saturating_pow(failures.saturating_sub(1)))
                .min(timing.max_backoff);
            tokio::time::sleep(wait).await;
        }
    }

    async fn follow_once(&self, job: &Job) -> Result<Followed, String> {
        let target = self.target(job.server_id).await?;
        let request = Request::new(new_id(), Action::JobFollow)
            .arg("id", job.id.clone())
            .arg("offset", job.host_offset);
        let mut events = agent::follow(self.0.transport.as_ref(), &target, &request)
            .await
            .map_err(|e| e.to_string())?;
        let mut state = job.state;
        let mut budget = LogBudget::new(
            self.0.limits,
            records::log_size(self.db(), &job.id)
                .await
                .map_err(|e| e.to_string())?,
        );
        // Past the limits, where the host's log is after the lines not kept, with their newest progress: stored with
        // the next heartbeat or the end, or after a run of lines, rather than once per line.
        let mut skipped: Option<(u64, Option<Progress>)> = None;
        let mut unsaved: u32 = 0;
        loop {
            let line =
                match tokio::time::timeout(self.0.timing.read_timeout, read_event(&mut events))
                    .await
                {
                    Err(_) | Ok(Ok(None)) => return Ok(Followed::Dropped),
                    Ok(Err(e)) => return Err(e),
                    Ok(Ok(Some(line))) => line,
                };
            if let Ok(event) = serde_json::from_slice::<FollowEvent>(&line) {
                match event {
                    FollowEvent::Log { offset, entry } => {
                        let progress = entry.progress;
                        if let Some(kept) = budget.admit(entry) {
                            records::append(self.db(), &job.id, &[kept], Some(offset))
                                .await
                                .map_err(|e| e.to_string())?;
                        } else {
                            let newest = progress.or_else(|| skipped.and_then(|(_, p)| p));
                            skipped = Some((offset, newest));
                            unsaved += 1;
                            if unsaved >= SKIPPED_PER_SAVE {
                                self.save_skipped(&job.id, &mut skipped).await?;
                                unsaved = 0;
                            }
                        }
                    }
                    FollowEvent::Heartbeat { state: now } => {
                        self.save_skipped(&job.id, &mut skipped).await?;
                        unsaved = 0;
                        if now != state && !now.is_final() {
                            records::set_state(self.db(), &job.id, now)
                                .await
                                .map_err(|e| e.to_string())?;
                            state = now;
                        }
                    }
                    FollowEvent::End { status } => {
                        if status.id != job.id {
                            return Err("The agent answered for another task.".into());
                        }
                        self.save_skipped(&job.id, &mut skipped).await?;
                        records::finish(self.db(), &status)
                            .await
                            .map_err(|e| e.to_string())?;
                        return Ok(Followed::Ended);
                    }
                }
                continue;
            }
            let answer =
                std::str::from_utf8(&line).map_err(|_| "The agent's answer is not valid.")?;
            return match Answer::parse(answer) {
                Err(e) if e.code == ErrorCode::NotFound => Ok(Followed::Unknown),
                Err(e) => Err(CallError::Agent(e).to_string()),
                Ok(_) => Err("The agent's answer is not valid.".into()),
            };
        }
    }
}

impl DbHosts {
    async fn save_skipped(
        &self,
        id: &str,
        skipped: &mut Option<(u64, Option<Progress>)>,
    ) -> Result<(), String> {
        match skipped.take() {
            Some((offset, progress)) => records::skip(self.db(), id, offset, progress)
                .await
                .map_err(|e| e.to_string()),
            None => Ok(()),
        }
    }
}

/// The next line of the stream, without its line break; `None` at the end.
async fn read_event(events: &mut Output) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    loop {
        let buf = events
            .fill_buf()
            .await
            .map_err(|e| format!("Reading from the server failed: {e}"))?;
        if buf.is_empty() {
            return Ok(None);
        }
        let (take, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        line.extend_from_slice(&buf[..take]);
        events.consume(take);
        if line.len() > MAX_EVENT_BYTES {
            return Err("The agent sent a line that is too long.".into());
        }
        if done {
            line.pop();
            return Ok(Some(line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_lowercase_uuid_v4() {
        let id = new_id();
        assert!(coolify_dbhost::protocol::is_id(&id), "{id}");
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(new_id(), id);
    }

    fn target(user: &str, host_key: HostKeyCheck) -> Target {
        Target {
            server_uuid: "s".into(),
            host: "192.0.2.10".into(),
            port: 22,
            user: user.into(),
            key: coolify_remote::PrivateKey::new("k", String::new()),
            connection_timeout: None,
            cloudflare_tunnel: false,
            force_disabled: false,
            host_key,
        }
    }

    #[test]
    fn database_hosts_need_root_and_an_enforced_pinned_key() {
        let pinned = HostKeyCheck::Pinned {
            keys: "ssh-ed25519 AAAA".into(),
            enforce: false,
        };
        let t = strict(target("root", pinned.clone())).unwrap();
        assert!(matches!(
            t.host_key,
            HostKeyCheck::Pinned { enforce: true, .. }
        ));
        assert!(strict(target("root", HostKeyCheck::Off)).is_err());
        assert!(strict(target("ubuntu", pinned)).is_err());
    }
}
