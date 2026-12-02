//! v4.7.9 `fail_deployments_of_stopped_workers()` and `fail_unattended_deployment()`
//! (bootstrap/helpers/applications.php), run by `CleanupInstanceStuffsJob`.
//!
//! Upstream: a worker that stopped during a deployment (for example killed by the kernel when the
//! Coolify host ran out of memory) never ends its job, so the deployment blocks the later
//! deployments of its application and holds a build slot of its server. The worker kills a job at
//! the deployment timeout of the server, and the reservation and each log entry update the row: a
//! reserved deployment without an update for longer than that timeout and a grace period has no
//! live worker.
//!
//! coolify-rs runs deployments in its own process and does not touch `updated_at` with each log
//! entry, so a deployment that this process is still running is never failed here (see
//! [`RunningDeployment`]).

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use coolify_db::applications::{self as apps, LogEntry};
use coolify_db::{deployment_queue as dq, servers};

use crate::Jobs;

/// `$graceSeconds`.
const GRACE_SECONDS: i64 = 600;

/// The reason in the log and the warning.
pub const STOPPED_WORKER_REASON: &str = "Deployment failed: the worker that ran it stopped, for example because the Coolify host ran out of memory. Check the free memory and deploy again.";

/// The deployments that this process runs now.
static RUNNING: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Marks a deployment as run by this process until it is dropped.
#[derive(Debug)]
pub struct RunningDeployment(i64);

impl RunningDeployment {
    pub fn start(queue_id: i64) -> Self {
        if let Ok(mut running) = RUNNING.lock() {
            running.insert(queue_id);
        }
        Self(queue_id)
    }
}

impl Drop for RunningDeployment {
    fn drop(&mut self) {
        if let Ok(mut running) = RUNNING.lock() {
            running.remove(&self.0);
        }
    }
}

fn runs_here(queue_id: i64) -> bool {
    RUNNING
        .lock()
        .map(|running| running.contains(&queue_id))
        .unwrap_or(true)
}

impl Jobs {
    /// `fail_deployments_of_stopped_workers()`: the number of failed deployments.
    pub async fn fail_deployments_of_stopped_workers(&self) -> Result<usize, String> {
        let ids = dq::stale_reserved_in_progress(&self.0.db, GRACE_SECONDS, Self::now())
            .await
            .map_err(|e| e.to_string())?;
        let mut failed = 0;
        for id in ids.into_iter().filter(|id| !runs_here(*id)) {
            let Ok(Some(deployment)) = apps::deployment_by_id(&self.0.db, id).await else {
                continue;
            };
            if self
                .fail_unattended_deployment(&deployment, STOPPED_WORKER_REASON)
                .await
            {
                failed += 1;
                // The helper container of the stopped worker can still run the build.
                let mut server_ids: Vec<i64> = [
                    deployment.int("server_id"),
                    deployment.int("build_server_id"),
                ]
                .into_iter()
                .flatten()
                .filter(|id| *id != 0)
                .collect();
                server_ids.dedup();
                for server_id in server_ids {
                    if let Ok(Some(row)) = servers::find_by_id(&self.0.db, server_id).await {
                        let jobs = self.clone();
                        tokio::spawn(async move {
                            if let Err(e) = jobs.cleanup_helper_containers(&row).await {
                                jobs.send_internal_notification(format!(
                                    "CleanupHelperContainersJob failed with error: {e}"
                                ));
                            }
                        });
                    }
                }
            }
        }
        Ok(failed)
    }

    /// `fail_unattended_deployment($deployment, $reason)`: fails an in-progress deployment that
    /// no job runs, and starts the deployments that it blocked. False when the deployment is no
    /// longer in progress.
    pub async fn fail_unattended_deployment(
        &self,
        deployment: &apps::Deployment,
        reason: &str,
    ) -> bool {
        let db = &self.0.db;
        match dq::fail_if_in_progress(db, deployment.id, Self::now()).await {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                tracing::warn!(error = %e, "could not fail an unattended deployment");
                return false;
            }
        }
        tracing::warn!("Deployment {} failed: {reason}", deployment.uuid);

        // The query update above fires no model event.
        self.sync_github_deployment(deployment.id);
        let timestamp = Self::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
        let entries: Vec<LogEntry> = [
            "========================================",
            reason,
            "========================================",
        ]
        .into_iter()
        .map(|output| LogEntry {
            command: None,
            output: output.to_owned(),
            kind: "stderr",
            timestamp: timestamp.clone(),
            hidden: false,
            batch: 1,
        })
        .collect();
        if let Err(e) = apps::append_log(db, deployment.id, &entries, Self::now()).await {
            tracing::warn!(error = %e, "could not log the failure of an unattended deployment");
        }

        if !matches!(
            apps::find_by_id(db, deployment.application_id).await,
            Ok(Some(_))
        ) {
            return true;
        }
        // `notify_deployment` leaves out the deployments of additional servers
        // (`parent_deployment_uuid`).
        crate::notifications::lookup::notify_deployment(
            db,
            self.0.encrypter.as_ref(),
            deployment.application_id,
            deployment.id,
            deployment.str("commit").unwrap_or_default(),
            false,
        )
        .await;
        // The failed deployment no longer holds its build slot, so the deployments it blocked can
        // start.
        if let Some(server_id) = deployment.int("server_id") {
            self.queue_next_deployment(deployment.application_id, server_id)
                .await;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_deployment_is_known_until_it_ends() {
        assert!(!runs_here(424_242));
        let guard = RunningDeployment::start(424_242);
        assert!(runs_here(424_242));
        drop(guard);
        assert!(!runs_here(424_242));
    }
}
