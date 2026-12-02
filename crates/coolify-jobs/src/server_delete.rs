//! Deleting a server: `ServersController::delete_server` and `Server\\Delete::delete` after their checks,
//! the `deleted` hook and `DeleteServer` with the deletes of the resources of the server (v4.7.9).

use coolify_db::servers::ServerRow;
use coolify_db::{
    applications as apps, databases as dbs, github_runners, servers, services as svc,
};

use crate::Jobs;
use crate::cloud::{self, DeleteFrom};

/// `DeleteServer::handle()`'s `removeFromServer`: the containers, volumes and files of the
/// resources are removed only when asked, when the cloud server is not deleted (a deleted cloud
/// server takes its containers with it) and when no other instance runs them (a transferred
/// server).
pub fn removes_resources_from_server(
    remove_resources_from_server: bool,
    from: DeleteFrom,
    transferred: bool,
) -> bool {
    remove_resources_from_server && !from.any() && !transferred
}

impl Jobs {
    /// Returns once the server is soft deleted (or, when its resources are removed from it, once
    /// their deletes are started); the rest runs behind the response, like upstream's queue.
    ///
    /// v4.7.9 `DeleteServer::deleteResources()`: the resources of the server are deleted one after
    /// the other, before the server and its destinations. Upstream gives each `DeleteResourceJob`
    /// the soft-deleted server, so their containers, volumes and files go too, unless
    /// `remove_resources_from_server` is false (`deleteFromCoolifyOnly`). The resource deletes
    /// here look their server up among the servers that are not deleted, so when they remove from
    /// the server they run before the soft delete. A delete only from Coolify runs after it: the
    /// jobs then find no server and remove the rows only.
    pub async fn delete_server(
        &self,
        row: ServerRow,
        from: DeleteFrom,
        remove_resources_from_server: bool,
    ) -> coolify_db::DbResult<()> {
        let db = &self.0.db;
        let transferred = crate::server::ServerInfo::from_row(&row).transferred;
        // `DeleteServer::handle()`: another Coolify instance manages the cloud server of a
        // transferred server.
        let from = if transferred {
            DeleteFrom::default()
        } else {
            from
        };
        let remove = removes_resources_from_server(remove_resources_from_server, from, transferred);
        // `$server->detachAdditionalApplications(stopContainers: $this->remove_resources_from_server)`:
        // applications that use the server only as an additional destination stay; they lose this
        // server. Their containers on this server are stopped and removed (best effort).
        let detached = servers::additional_applications(db, row.id).await?;
        let detached_ids: Vec<i64> = detached.iter().map(|a| a.id).collect();
        let on_server = apps::list_for_server(db, row.id).await?;
        if remove_resources_from_server && !transferred {
            for application in on_server.iter().filter(|a| detached_ids.contains(&a.id)) {
                if let Some(error) = self.stop_application_on(application, row.id).await {
                    tracing::warn!(
                        application_id = application.id,
                        server_id = row.id,
                        error = %error,
                        "Could not stop the containers of an application on a deleted server."
                    );
                }
            }
        }
        servers::detach_additional_applications(db, row.id, &detached_ids).await?;
        // `$server->primaryResources()`.
        let applications: Vec<_> = on_server
            .into_iter()
            .filter(|a| !detached_ids.contains(&a.id))
            .collect();
        let databases = dbs::list_for_server(db, row.id).await?;
        let services = svc::list_for_server(db, row.id).await?;
        let has_resources =
            !applications.is_empty() || !databases.is_empty() || !services.is_empty();
        let deletes_first = remove && has_resources;
        // `cleanup:stucked-resources` runs this for a server that is soft deleted already; its
        // `deleted_at` stays.
        let trashed = row.record.get("deleted_at").is_some_and(|v| !v.is_null());
        if !deletes_first {
            if !trashed {
                servers::soft_delete(db, row.id, Self::now()).await?;
            }
            self.fail_queued_deployments(row.id).await;
        }
        // Nothing to wait for or call: the rows go before the response.
        if !has_resources && !from.any() {
            self.finish_delete_server(&row, from, true).await;
            return Ok(());
        }
        let jobs = self.clone();
        tokio::spawn(async move {
            // `(new DeleteResourceJob($resource, dockerCleanup: false, deleteFromCoolifyOnly: ! $removeFromServer))->handle()`,
            // one after the other. A resource whose server does not respond is still deleted
            // from Coolify; a delete that fails keeps the server soft deleted.
            let mut deleted = true;
            for a in applications {
                let id = a.id;
                if let Err(e) = jobs
                    .spawn_application_delete(a, true, true, true, false)
                    .await
                {
                    deleted = false;
                    tracing::error!(
                        server_id = row.id,
                        resource_type = "App\\Models\\Application",
                        resource_id = id,
                        error = %e,
                        "Failed to delete a resource of a deleted server"
                    );
                }
            }
            for d in databases {
                let uuid = d.uuid.clone();
                if let Err(e) = jobs
                    .spawn_database_delete(d, true, true, false, false)
                    .await
                {
                    deleted = false;
                    tracing::error!(
                        server_id = row.id,
                        resource_uuid = %uuid,
                        error = %e,
                        "Failed to delete a resource of a deleted server"
                    );
                }
            }
            for s in services {
                let uuid = s.uuid.clone();
                if let Err(e) = jobs.spawn_service_delete(s, true, true, true, false).await {
                    deleted = false;
                    tracing::error!(
                        server_id = row.id,
                        resource_type = "App\\Models\\Service",
                        resource_uuid = %uuid,
                        error = %e,
                        "Failed to delete a resource of a deleted server"
                    );
                }
            }
            if deletes_first {
                if let Err(e) = servers::soft_delete(&jobs.0.db, row.id, Self::now()).await {
                    tracing::error!(server_uuid = %row.uuid, error = %e, "Failed to delete the server");
                    return;
                }
                jobs.fail_queued_deployments(row.id).await;
            }
            jobs.finish_delete_server(&row, from, deleted).await;
        });
        Ok(())
    }

    /// `DeleteServer::handle`.
    async fn finish_delete_server(
        &self,
        row: &ServerRow,
        from: DeleteFrom,
        resources_deleted: bool,
    ) {
        // v4.7.5 `stopSentinel()`: a Sentinel that keeps running would push to Coolify for a
        // server that no longer exists.
        if !from.hetzner && !from.vultr && !from.digitalocean {
            self.stop_sentinel_before_delete(row).await;
        }
        if let Err(e) = cloud::delete_from_providers(self, row, from).await {
            tracing::error!(server_uuid = %row.uuid, error = %e, "DeleteServer failed; the server stays soft deleted");
            return;
        }
        // `GithubRunnerExecution::deleteAndDeregister`; the rows go with `forceDelete()`.
        for e in github_runners::occupying_on_server(&self.0.db, row.id)
            .await
            .unwrap_or_default()
        {
            if let Some(runner_id) = e.runner_id {
                self.spawn_deregister_runner(e.github_app_id, runner_id);
            }
        }
        // v4.7.9: the server stays soft-deleted, so no resource is left without a server.
        // `cleanup:stucked-resources` retries it.
        if !resources_deleted {
            return;
        }
        if let Err(e) = servers::force_delete(&self.0.db, row.id).await {
            tracing::error!(server_uuid = %row.uuid, error = %e, "Failed to force delete server from Coolify");
        }
        self.remote().forget_host_key(&row.uuid);
    }

    /// `DeleteServer::stopSentinel()`.
    async fn stop_sentinel_before_delete(&self, row: &ServerRow) {
        let info = crate::server::ServerInfo::from_row(row);
        if info.transferred
            || info.setting_bool("is_sentinel_enabled") != Some(true)
            || !info.is_functional()
        {
            return;
        }
        let Ok(target) = info.target(self).await else {
            return;
        };
        // `instant_remote_process([...], $server, false, timeout: 30, maxAttempts: 1)`.
        if let Err(e) = self
            .remote()
            .run(
                &target,
                &["docker rm -f coolify-sentinel"],
                coolify_remote::RunOptions::op("server.delete.stop_sentinel")
                    .attempts(1)
                    .timeout(std::time::Duration::from_secs(30)),
            )
            .await
        {
            tracing::warn!(
                server_id = row.id,
                error = %e.message,
                "Failed to stop Sentinel before deleting the server"
            );
        }
    }

    /// `Server::failQueuedDeployments`: v4.7.9 also sets `finished_at`.
    async fn fail_queued_deployments(&self, server_id: i64) {
        let db = &self.0.db;
        let Ok(queued) = apps::queued_on_server(db, server_id).await else {
            return;
        };
        for d in queued {
            let updated = sqlx::query(
                "UPDATE application_deployment_queues SET status = 'failed', finished_at = $2, updated_at = $2 WHERE id = $1 AND status = 'queued'",
            )
            .bind(d.id)
            .bind(Self::now())
            .execute(db.pool())
            .await
            .map(|r| r.rows_affected())
            .unwrap_or(0);
            if updated > 0 {
                let now = Self::now();
                let entry = apps::LogEntry {
                    command: None,
                    output: "The server was deleted.".to_owned(),
                    kind: "stderr",
                    timestamp: now.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
                    hidden: false,
                    batch: 1,
                };
                let _ = apps::append_log(db, d.id, &[entry], now).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resources_are_removed_from_the_server_only_when_it_stays() {
        let none = DeleteFrom::default();
        let hetzner = DeleteFrom {
            hetzner: true,
            ..DeleteFrom::default()
        };
        assert!(removes_resources_from_server(true, none, false));
        assert!(!removes_resources_from_server(false, none, false));
        assert!(!removes_resources_from_server(true, hetzner, false));
        assert!(!removes_resources_from_server(true, none, true));
    }
}
