//! `StopApplication` and `DeleteResourceJob` for applications on one server.

use chrono::Utc;
use coolify_db::applications::{self as apps, ApplicationRow};
use coolify_db::resource_ops as ops;
use coolify_db::servers::{self, ColumnValue};
use coolify_remote::RunOptions;
use coolify_remote::shell::quote;
use serde_json::Value;

use crate::Jobs;
use crate::notifications::resource_stopped;
use crate::server::ServerInfo;

/// `$application->settings->stopGracePeriodSeconds()`.
fn stop_grace_seconds(a: &ApplicationRow) -> u64 {
    a.setting_int("stop_grace_period")
        .filter(|g| (1..=3600).contains(g))
        .and_then(|g| u64::try_from(g).ok())
        .unwrap_or(30)
}

impl Jobs {
    /// The application's containers on its server (`getCurrentApplicationContainerStatus`).
    pub async fn application_containers(
        &self,
        target: &coolify_remote::Target,
        uuid: &str,
        previews: bool,
    ) -> Result<Vec<Value>, String> {
        let lines = [
            format!(
                "docker ps -a --filter 'label=coolify.applicationUuid={uuid}' --format '{{{{json .}}}}'"
            ),
            format!(
                "docker ps -a --filter 'label=coolify.applicationId' --filter 'label=com.docker.compose.project={uuid}' --format '{{{{json .}}}}'"
            ),
            format!(
                "docker ps -a --filter 'label=coolify.applicationId' --filter 'name={uuid}' --format '{{{{json .}}}}'"
            ),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let out = self
            .remote()
            .run(target, &refs, RunOptions::op("application.containers"))
            .await
            .map_err(|e| e.message)?
            .unwrap_or_default();
        let mut ids: Vec<String> = Vec::new();
        let mut containers = Vec::new();
        for line in out.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let id = v
                .get("ID")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if ids.contains(&id) {
                continue;
            }
            ids.push(id);
            let labels = v.get("Labels").and_then(Value::as_str).unwrap_or_default();
            if previews
                || !labels.contains("coolify.pullRequestId=")
                || labels.contains("coolify.pullRequestId=0")
            {
                containers.push(v);
            }
        }
        Ok(containers)
    }

    /// `StopApplication::handle($application, $previewDeployments, ..., $resetRestartCount, $removeContainers)`:
    /// the error message when something failed (nothing is written then). Runs on the main server and
    /// on every additional server.
    pub async fn stop_application(
        &self,
        a: &ApplicationRow,
        previews: bool,
        reset_restart_count: bool,
        remove: bool,
    ) -> Option<String> {
        resource_stopped::expect_stop(resource_stopped::APPLICATION, a.id, stop_grace_seconds(a));
        let db = &self.0.db;
        let server_id = a.server_id()?;
        let mut server_ids = vec![server_id];
        server_ids.extend(
            ops::additional_server_ids(db, a.id)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|id| *id != server_id),
        );
        let mut container_present = !remove;
        let mut errors: Vec<String> = Vec::new();
        for id in server_ids {
            let Some(row) = servers::find_by_id(db, id).await.ok().flatten() else {
                continue;
            };
            let server = ServerInfo::from_row(&row);
            if !server.is_functional() {
                let name = row
                    .record
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                errors.push(format!("Server {name} is not functional."));
                continue;
            }
            match server.target(self).await {
                Err(e) => errors.push(e),
                Ok(t) if server.is_swarm() => {
                    container_present = false;
                    let stack = format!("docker stack rm {}", quote(&a.uuid));
                    if let Err(e) = self
                        .remote()
                        .run(&t, &[&stack], RunOptions::op("application.stop"))
                        .await
                    {
                        errors.push(e.message);
                    }
                }
                Ok(t) => {
                    errors.extend(
                        self.stop_containers_on(a, &server, &t, previews, remove)
                            .await,
                    );
                }
            }
        }
        if !errors.is_empty() {
            let message = errors.join(" ");
            tracing::warn!(application = %a.uuid, error = %message, "Failed to stop application");
            return Some(message);
        }
        let mut values = vec![
            ("status", ColumnValue::Text(Some("exited:unhealthy".into()))),
            ("container_present", ColumnValue::Bool(container_present)),
        ];
        if reset_restart_count {
            values.extend([
                ("restart_count", ColumnValue::Int(0)),
                ("last_restart_at", ColumnValue::Text(None)),
                ("last_restart_type", ColumnValue::Text(None)),
                ("restart_limit_reached", ColumnValue::Bool(false)),
            ]);
        }
        let _ = apps::update_if_changed(db, a.id, &values, Utc::now().naive_utc()).await;
        None
    }

    /// `StopApplicationOneServer::run`: the error message when something failed.
    pub async fn stop_application_on(&self, a: &ApplicationRow, server_id: i64) -> Option<String> {
        let db = &self.0.db;
        let row = servers::find_by_id(db, server_id).await.ok().flatten()?;
        let server = ServerInfo::from_row(&row);
        if !server.is_functional() {
            return Some("Server is not functional".to_owned());
        }
        let t = match server.target(self).await {
            Ok(t) => t,
            Err(e) => return Some(e),
        };
        let errors = self.stop_containers_on(a, &server, &t, false, true).await;
        (!errors.is_empty()).then(|| errors.join(" "))
    }

    /// The loop over `getCurrentApplicationContainerStatus()` of `StopApplication`.
    async fn stop_containers_on(
        &self,
        a: &ApplicationRow,
        server: &ServerInfo,
        t: &coolify_remote::Target,
        previews: bool,
        remove: bool,
    ) -> Vec<String> {
        let containers = match self.application_containers(t, &a.uuid, previews).await {
            Ok(c) => c,
            Err(e) => return vec![e],
        };
        let grace = a
            .setting_int("stop_grace_period")
            .filter(|g| (1..=3600).contains(g))
            .unwrap_or(30);
        let mut errors = Vec::new();
        for c in containers {
            let Some(n) = c.get("Names").and_then(Value::as_str) else {
                continue;
            };
            let mut cmds = vec![crate::databases::docker_stop_command(
                u32::try_from(grace).unwrap_or(30),
                &quote(n),
                server.docker_version(),
            )];
            if remove {
                cmds.push(format!("docker rm -f {}", quote(n)));
            }
            let refs: Vec<&str> = cmds.iter().map(String::as_str).collect();
            if let Err(e) = self
                .remote()
                .run(t, &refs, RunOptions::op("application.stop"))
                .await
            {
                errors.push(e.message);
            }
        }
        errors
    }

    /// `StopApplication::dispatch(...)` from the API and the UI.
    pub fn spawn_application_stop(&self, a: ApplicationRow) {
        let jobs = self.clone();
        tokio::spawn(async move {
            jobs.stop_application(&a, false, true, true).await;
        });
    }

    /// `StopApplicationPreview::handle`.
    pub async fn stop_application_preview(
        &self,
        a: &ApplicationRow,
        preview_id: i64,
        pull_request_id: i64,
        reset_restart_count: bool,
        remove_container: bool,
    ) {
        resource_stopped::expect_stop(
            resource_stopped::APPLICATION_PREVIEW,
            preview_id,
            stop_grace_seconds(a),
        );
        let db = &self.0.db;
        let now = Self::now();
        if let Some(server_id) = a.server_id()
            && let Ok(Some(row)) = servers::find_by_id(db, server_id).await
            && let server = ServerInfo::from_row(&row)
            && let Ok(t) = server.target(self).await
        {
            let label = format!("coolify.pullRequestId={pull_request_id}");
            let containers = self
                .application_containers(&t, &a.uuid, true)
                .await
                .unwrap_or_default();
            let grace = a
                .setting_int("stop_grace_period")
                .filter(|g| (1..=3600).contains(g))
                .unwrap_or(30);
            for c in containers {
                let labels = c.get("Labels").and_then(Value::as_str).unwrap_or_default();
                if !labels.split(',').any(|l| l == label) {
                    continue;
                }
                let Some(n) = c.get("Names").and_then(Value::as_str) else {
                    continue;
                };
                let mut cmds = vec![crate::databases::docker_stop_command(
                    u32::try_from(grace).unwrap_or(30),
                    &quote(n),
                    server.docker_version(),
                )];
                if remove_container {
                    cmds.push(format!("docker rm -f {}", quote(n)));
                }
                let refs: Vec<&str> = cmds.iter().map(String::as_str).collect();
                let _ = self
                    .remote()
                    .run_quiet(&t, &refs, RunOptions::op("application.stop"))
                    .await;
            }
        }
        let _ = coolify_db::application_ops::update_preview(
            db,
            preview_id,
            &[("status", ColumnValue::Text(Some("exited".into())))],
            now,
        )
        .await;
        if reset_restart_count {
            let _ =
                coolify_db::application_ops::reset_preview_restart_limit(db, preview_id, now).await;
        }
    }

    /// `DeleteResourceJob` for an application (already soft deleted). v4.7.9: `delete_backups`
    /// (`deleteBackups`) deletes the backup files too; else only the schedules go.
    pub fn spawn_application_delete(
        &self,
        a: ApplicationRow,
        delete_volumes: bool,
        delete_configurations: bool,
        delete_networks: bool,
        delete_backups: bool,
    ) -> tokio::task::JoinHandle<()> {
        let jobs = self.clone();
        tokio::spawn(async move {
            let db = jobs.0.db.clone();
            jobs.cancel_active_deployments_of_deleted(&a).await;
            if let Some(e) = jobs.stop_application(&a, true, true, true).await
                && e != "Server is not functional"
                && let Some(server_id) = a.server_id()
            {
                jobs.notify_remote_cleanup_failed(
                    a.str("name").unwrap_or_default(),
                    a.int("environment_id"),
                    server_id,
                    &e,
                )
                .await;
            }
            if let Some(server_id) = a.server_id()
                && let Ok(Some(row)) = servers::find_by_id(&db, server_id).await
                && let Ok(t) = ServerInfo::from_row(&row).target(&jobs).await
            {
                let mut cmds: Vec<String> = Vec::new();
                if delete_configurations
                    && let Some(cmd) = delete_configurations_command(
                        &a.uuid,
                        &coolify_db::application_ops::preview_pull_request_ids_with_trashed(
                            &db, a.id,
                        )
                        .await
                        .unwrap_or_default(),
                    )
                {
                    cmds.push(cmd);
                }
                if delete_volumes {
                    // `deleteVolumes()`: skips volumes shared with a SQLite database.
                    for name in ops::own_volume_names(&db, a.id).await.unwrap_or_default() {
                        cmds.push(format!("docker volume rm -f {}", quote(&name)));
                    }
                }
                if delete_networks {
                    cmds.push(format!(
                        "docker network disconnect {} coolify-proxy",
                        a.uuid
                    ));
                    cmds.push(format!("docker network rm {}", a.uuid));
                }
                // One SSH call each, errors ignored.
                for cmd in cmds {
                    let _ = jobs
                        .remote()
                        .run_quiet(&t, &[&cmd], RunOptions::op("application.delete"))
                        .await;
                }
            }
            // v4.7.9 `if ($this->deleteBackups) $this->deleteBackupFiles()`.
            let owners = [(apps::MORPH, a.id)];
            if delete_backups {
                let server = match a.server_id() {
                    Some(id) => servers::find_by_id(&db, id)
                        .await
                        .ok()
                        .flatten()
                        .map(|r| ServerInfo::from_row(&r)),
                    None => None,
                };
                jobs.delete_backup_files(
                    a.str("name").unwrap_or_default(),
                    a.int("environment_id"),
                    server.as_ref(),
                    &owners,
                    &[],
                )
                .await;
            }
            // `deleteLocalResource()`: the volume backup schedules go with the application.
            jobs.delete_volume_backup_schedule_rows(&owners).await;
            // `$resource->maintenanceServers()` before the rows go.
            let maintenance_servers = if a.bool("is_maintenance_enabled") {
                let mut ids: Vec<i64> = a.server_id().into_iter().collect();
                ids.extend(
                    ops::additional_server_ids(&db, a.id)
                        .await
                        .unwrap_or_default(),
                );
                ids
            } else {
                Vec::new()
            };
            // `HasImageScans` (the model's `deleting` hook): the scans, scan rules, ignores and
            // notification state of the application go with it.
            if let Err(e) =
                coolify_db::image_scans::delete_resource_data(&db, apps::MORPH, a.id).await
            {
                tracing::warn!(application = %a.uuid, error = %e, "image scan data could not be deleted");
            }
            if let Err(e) = apps::force_delete(&db, a.id, Utc::now().naive_utc()).await {
                tracing::warn!(application = %a.uuid, error = %e, "application rows could not be deleted");
            }
            if let Err(e) =
                crate::server_ops::proxy::sync_maintenance_pages(&jobs, &maintenance_servers).await
            {
                tracing::warn!(application = %a.uuid, error = %e, "Maintenance page cleanup failed while deleting resource.");
            }
        })
    }
}

/// `Application::deleteConfigurations()` (v4.7.9): the folder of the application and the own
/// folders of its previews (`deploymentWorkdir()`), also of deleted previews. A uuid such as `..`
/// would point the folder at its parent, so only a plain uuid is removed.
pub fn delete_configurations_command(uuid: &str, pull_request_ids: &[i64]) -> Option<String> {
    if uuid.is_empty()
        || !uuid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    let workdir = format!("/data/coolify/applications/{uuid}");
    let mut paths = vec![crate::compose_parser::php::escapeshellarg(&workdir)];
    for pr in pull_request_ids {
        paths.push(crate::compose_parser::php::escapeshellarg(
            &crate::compose_parser::volumes::add_preview_deployment_suffix(&workdir, *pr),
        ));
    }
    Some(format!("rm -rf {}", paths.join(" ")))
}

impl Jobs {
    /// `DeleteResourceJob::cancelActiveDeployments($application)` (v4.7.9, 437c09fb1): the
    /// deployment records go with the application, and the helper cleanup keeps helper containers
    /// without a record, so a running build would go on until it ends. The cancelled deployments
    /// free their build slots for queued deployments of other applications.
    async fn cancel_active_deployments_of_deleted(&self, a: &ApplicationRow) {
        let db = &self.0.db;
        let now = Utc::now().naive_utc();
        let active = apps::deployments_with_status(db, a.id, &["queued", "in_progress"])
            .await
            .unwrap_or_default();
        let mut server_ids: Vec<i64> = Vec::new();
        for d in &active {
            let _ = apps::update_deployment(
                db,
                d.id,
                &[
                    (
                        "status",
                        ColumnValue::Text(Some("cancelled-by-user".into())),
                    ),
                    ("finished_at", ColumnValue::Time(now)),
                ],
                now,
            )
            .await;
            let entry = apps::LogEntry {
                command: None,
                output: "Deployment cancelled: the application was deleted.".into(),
                kind: "stderr",
                timestamp: Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
                hidden: false,
                batch: 1,
            };
            let _ = apps::append_log(db, d.id, &[entry], now).await;
            self.cleanup_cancelled_deployment(d).await;
            if let Some(id) = d.int("server_id")
                && !server_ids.contains(&id)
            {
                server_ids.push(id);
            }
        }
        for server_id in server_ids {
            // `next_after_cancel($server)`.
            self.queue_next_deployment(a.id, server_id).await;
        }
    }

    /// `CleanupCancelledDeployment::run`: removes the helper container of a cancelled deployment,
    /// on the build server and on the deployment server (`helperContainerServers()`: a restart
    /// creates the helper on the deployment server even when a build server was selected).
    pub async fn cleanup_cancelled_deployment(&self, d: &apps::Deployment) {
        let db = &self.0.db;
        let server_id = d.int("server_id");
        let mut ids: Vec<i64> = Vec::new();
        for id in [d.int("build_server_id"), server_id].into_iter().flatten() {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut rows = Vec::new();
        for id in ids {
            if let Ok(Some(row)) = servers::find_by_id(db, id).await {
                rows.push(row);
            }
        }
        // A removed helper cannot stop the Railpack builder, which keeps the memory of its builds.
        let railpack = matches!(
            apps::find_with_trashed(db, d.application_id).await,
            Ok(Some(a)) if a.str("build_pack") == Some("railpack")
        );
        let stop_builder = if railpack {
            Some(crate::server_ops::cleanup::railpack_builder_helper_command(
                &crate::server_ops::cleanup::helper_image(db).await,
                "true",
            ))
        } else {
            None
        };
        // `Server::whereTeamId($teamId)`: the team of the deployment server.
        let team = rows
            .iter()
            .find(|r| Some(r.id) == server_id)
            .map(|r| r.team_id);
        let (mut stopped, mut failed) = (false, rows.is_empty());
        for row in rows
            .into_iter()
            .filter(|r| team.is_none_or(|t| r.team_id == t))
        {
            let Ok(t) = ServerInfo::from_row(&row).target(self).await else {
                failed = true;
                continue;
            };
            let out = self
                .remote()
                .run_quiet(
                    &t,
                    &[&format!(
                        "docker ps -a --filter name={} --format '{{{{.Names}}}}'",
                        d.uuid
                    )],
                    RunOptions::op("deployment.cancel"),
                )
                .await
                .unwrap_or_default();
            if out.lines().any(|l| l.trim() == d.uuid) {
                let _ = self
                    .remote()
                    .run_quiet(
                        &t,
                        &[&format!("docker rm -f {}", d.uuid)],
                        RunOptions::op("deployment.cancel"),
                    )
                    .await;
                stopped = true;
                if let Some(command) = &stop_builder {
                    let _ = self
                        .remote()
                        .run_quiet(&t, &[command.as_str()], RunOptions::op("deployment.cancel"))
                        .await;
                }
            }
        }
        let message = if stopped {
            Some("Deployment container stopped.")
        } else if !failed {
            Some("Deployment container not yet started. Will be cancelled when job checks status.")
        } else {
            None
        };
        let now = Utc::now().naive_utc();
        if let Some(m) = message {
            let entry = apps::LogEntry {
                command: None,
                output: m.to_owned(),
                kind: "stdout",
                timestamp: Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
                hidden: false,
                batch: 1,
            };
            let _ = apps::append_log(db, d.id, &[entry], now).await;
        }
        let _ = apps::update_deployment(
            db,
            d.id,
            &[("current_process_id", ColumnValue::Text(None))],
            now,
        )
        .await;
    }
}

impl Jobs {
    /// `InternalAccess::loadCurrentInternalHostname`: the first running container, else the first one.
    pub async fn application_container_name(&self, a: &ApplicationRow) -> Option<String> {
        let row = servers::find_by_id(&self.0.db, a.server_id()?)
            .await
            .ok()
            .flatten()?;
        let t = ServerInfo::from_row(&row).target(self).await.ok()?;
        let containers = self.application_containers(&t, &a.uuid, false).await.ok()?;
        let running = containers
            .iter()
            .find(|c| c.get("State").and_then(Value::as_str) == Some("running"));
        running
            .or(containers.first())
            .and_then(|c| c.get("Names").and_then(Value::as_str))
            .map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Application::deleteConfigurations()` (v4.7.9): the folders of the previews go too, and a
    /// uuid that is not plain removes nothing.
    #[test]
    fn delete_configurations_removes_the_preview_folders() {
        assert_eq!(
            delete_configurations_command("abc123", &[]).as_deref(),
            Some("rm -rf '/data/coolify/applications/abc123'")
        );
        assert_eq!(
            delete_configurations_command("abc123", &[3, 7]).as_deref(),
            Some(
                "rm -rf '/data/coolify/applications/abc123' '/data/coolify/applications/abc123-pr-3' '/data/coolify/applications/abc123-pr-7'"
            )
        );
        assert_eq!(delete_configurations_command("..", &[]), None);
        assert_eq!(delete_configurations_command("", &[]), None);
        assert_eq!(delete_configurations_command("a/b", &[]), None);
    }
}
