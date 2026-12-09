//! Background work on managed servers.
//!
//! Upstream runs these as queued jobs (Redis/Horizon). coolify-rs runs them on
//! tokio tasks in the API process (ADR 0009): a job is lost if the process
//! restarts, and one validation per server runs at a time.

pub mod applications;
pub mod checks;
pub mod clone_volume_data;
pub mod cloud;
pub mod compose_parser;
pub mod databases;
pub mod file_browser;
pub mod first_run;
pub mod git_http;
pub mod gitea;
pub mod github;
pub mod github_deployments;
pub mod gitlab;
pub mod image_scan;
pub mod integrations;
pub mod kernel;
pub mod kernel_resources;
pub mod notifications;
pub mod schedule_sources;
pub mod scheduled_task;
pub mod scheduler;
pub mod server;
mod server_delete;
pub mod server_ops;
pub mod server_transfer;
pub mod services;
pub mod storages;
pub mod updates;
mod validate;
pub mod validate_new_cloud_server;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use chrono::{NaiveDateTime, SubsecRound, Utc};
use coolify_compat::Encrypter;
use coolify_db::Db;
use coolify_remote::Remote;
use serde::Serialize;

pub use checks::Wording;

/// Checkpoints of a running or finished validation, as the Livewire
/// `ValidateAndInstall` component exposes them. `None` means not reached.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Progress {
    pub running: bool,
    pub uptime: Option<bool>,
    pub supported_os_type: Option<bool>,
    pub prerequisites_installed: Option<bool>,
    pub docker_installed: Option<bool>,
    pub docker_compose_installed: Option<bool>,
    pub docker_version: Option<bool>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Jobs(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    db: Db,
    remote: Remote,
    encrypter: Option<Encrypter>,
    running: Mutex<HashSet<i64>>,
    progress: Mutex<HashMap<i64, Progress>>,
    /// Databases with a start or restart in progress (`DatabaseOperationReservation`).
    db_ops: Mutex<HashSet<String>>,
    /// `config('constants.coolify.version')`, for the `coolify.version` label.
    version: std::sync::OnceLock<String>,
    /// `WithoutOverlapping` locks of scheduled jobs: expiry and owner by key.
    overlap_locks: Mutex<HashMap<String, (std::time::Instant, String)>>,
    /// ADR 0019's limits for services; unset while `COOLIFY_RS_SERVICE_LIMITS` is off.
    service_limits: std::sync::OnceLock<services::limits::Settings>,
}

impl Jobs {
    pub fn new(db: Db, remote: Remote, encrypter: Option<Encrypter>) -> Self {
        let jobs = Self(Arc::new(Inner {
            db,
            remote,
            encrypter,
            running: Mutex::new(HashSet::new()),
            progress: Mutex::new(HashMap::new()),
            db_ops: Mutex::new(HashSet::new()),
            version: std::sync::OnceLock::new(),
            overlap_locks: Mutex::new(HashMap::new()),
            service_limits: std::sync::OnceLock::new(),
        }));
        jobs.listen_for_host_key_mismatches();
        jobs
    }

    /// `SshMultiplexingHelper::noticeHostKeyMismatch()`: an SSH process that reports a changed
    /// host key starts one connection check of that server, which saves the new key as pending
    /// and notifies the team.
    fn listen_for_host_key_mismatches(&self) {
        // Outside a runtime (a synchronous caller) nothing can listen.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        self.0.remote.on_host_key_mismatch(tx);
        // A weak reference: the listener ends with the last `Jobs`.
        let inner = Arc::downgrade(&self.0);
        runtime.spawn(async move {
            while let Some((server_uuid, _stderr)) = rx.recv().await {
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                let jobs = Jobs(inner);
                tokio::spawn(async move {
                    server_ops::host_key::noticed(&jobs, &server_uuid).await;
                });
            }
        });
    }

    /// Sets the Coolify version this instance reports (`config('constants.coolify.version')`) once
    /// at startup.
    pub fn set_version(&self, version: String) {
        notifications::set_version(&version);
        let _ = self.0.version.set(version);
    }

    /// `config('constants.coolify.version')`: the Coolify release this build takes over, not the
    /// coolify-rs release ([`coolify_domain::version::RELEASE`]).
    pub fn version(&self) -> String {
        self.0
            .version
            .get()
            .cloned()
            .unwrap_or_else(|| coolify_domain::version::COOLIFY_VERSION.into())
    }

    /// Turns on ADR 0019's limits for services, once at startup.
    pub fn set_service_limits(&self, settings: services::limits::Settings) {
        let _ = self.0.service_limits.set(settings);
    }

    /// ADR 0019's settings; `None` while `COOLIFY_RS_SERVICE_LIMITS` is off.
    pub fn service_limits(&self) -> Option<services::limits::Settings> {
        self.0.service_limits.get().copied()
    }

    pub fn encrypter(&self) -> Option<&Encrypter> {
        self.0.encrypter.as_ref()
    }

    pub fn remote(&self) -> &Remote {
        &self.0.remote
    }

    pub(crate) fn now() -> NaiveDateTime {
        Utc::now().naive_utc().trunc_subsecs(0)
    }

    /// Starts `ValidateServer` for a server unless one is already running.
    /// Returns false when a validation was already in progress.
    pub fn spawn_validation(
        &self,
        server_id: i64,
        team_id: i64,
        uuid: String,
        wording: Wording,
    ) -> bool {
        {
            let mut running = self.0.running.lock().unwrap_or_else(|p| p.into_inner());
            if !running.insert(server_id) {
                return false;
            }
        }
        self.set_progress(server_id, |p| {
            *p = Progress {
                running: true,
                ..Progress::default()
            }
        });
        let jobs = self.clone();
        tokio::spawn(async move {
            let result = validate::run(&jobs, server_id, team_id, &uuid, wording).await;
            if let Err(e) = &result {
                // The job failed: the message is in validation_logs, or for a
                // command that threw (as upstream's failed job) only here.
                tracing::info!(server_uuid = %uuid, error = %e, "server validation failed");
                let shown = checks::html_escape(e);
                jobs.set_progress(server_id, |p| {
                    p.error.get_or_insert(shown);
                });
            }
            jobs.set_progress(server_id, |p| p.running = false);
            jobs.0
                .running
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&server_id);
        });
        true
    }

    /// Latest checkpoints of a server's validation since this process started.
    pub fn progress(&self, server_id: i64) -> Option<Progress> {
        self.0
            .progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&server_id)
            .cloned()
    }

    fn set_progress(&self, server_id: i64, f: impl FnOnce(&mut Progress)) {
        let mut map = self.0.progress.lock().unwrap_or_else(|p| p.into_inner());
        f(map.entry(server_id).or_default());
    }

    /// Runs a validation to completion on the current task (tests).
    pub async fn validate_now(
        &self,
        server_id: i64,
        team_id: i64,
        uuid: &str,
        wording: Wording,
    ) -> Result<(), String> {
        self.set_progress(server_id, |p| {
            *p = Progress {
                running: true,
                ..Progress::default()
            }
        });
        let r = validate::run(self, server_id, team_id, uuid, wording).await;
        self.set_progress(server_id, |p| p.running = false);
        r
    }
}
