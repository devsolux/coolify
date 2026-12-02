//! The scheduled jobs that act on resources and on servers: `cleanup:stucked-resources`,
//! `CleanupHelperContainersJob`, `CleanupOrphanedPreviewContainersJob`, `RegenerateSslCertJob`,
//! `ServerCloudProviderStatusCheckJob`, and the `save()` of `S3Storage::testConnection`.

use std::time::Duration;

use coolify_db::applications as apps;
use coolify_db::database_parts as parts;
use coolify_db::databases::{self as dbs, Kind};
use coolify_db::instance_jobs as queries;
use coolify_db::records::Record;
use coolify_db::servers::{self, ServerRow};
use coolify_db::services as svc;
use coolify_remote::RunOptions;
use coolify_remote::shell::quote;
use regex::Regex;
use serde_json::Value;

use crate::Jobs;
use crate::notifications::{self, Mail, Notification, SslResource, lookup, notify};
use crate::scheduler::allowed;
use crate::server::ServerInfo;

/// `CleanupHelperContainersJob::helperContainersCommand`.
const HELPER_CONTAINERS_COMMAND: &str = r#"docker container ps --format '{{json .}}' | jq -s 'map(select(.Image|test("(^|/)coollabsio/coolify-helper(:|@)")))'"#;

/// `ServerCloudProviderStatusCheckJob::$timeout`.
const PROVIDER_CHECK_TIMEOUT: Duration = Duration::from_secs(120);

impl Jobs {
    /// `ServerCloudProviderStatusCheckJob::dispatch($server)`. `Server::refresh*State` also keeps a
    /// transferred server away from the provider.
    pub(crate) fn spawn_cloud_provider_status_check(&self, server_id: i64) {
        let jobs = self.clone();
        tokio::spawn(async move {
            let Ok(Some(row)) = servers::find_by_id(&jobs.0.db, server_id).await else {
                return;
            };
            let check = crate::cloud::refresh_cloud_provider_state(&jobs, &row);
            match tokio::time::timeout(PROVIDER_CHECK_TIMEOUT, check).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    tracing::debug!(server_id, error = %e, "Cloud provider status check failed");
                }
                Err(_) => {
                    tracing::debug!(server_id, "Cloud provider status check timed out");
                }
            }
        });
    }

    /// `removeOldBackups($backup)` of `CleanupInstanceStuffsJob::enforceBackupRetention`.
    pub(crate) async fn enforce_backup_retention(&self, backup_id: i64) -> Result<(), String> {
        let db = &self.0.db;
        let Some(backup) = parts::backup_by_id(db, backup_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        let Some(database) = self.backup_database(&backup).await else {
            return Ok(());
        };
        let server = self.server_for(&database).await?;
        self.remove_old_backups(&backup, &database, &server).await
    }

    /// The `$storage->testConnection(shouldSave: true)` of `RevalidateUnusableS3StoragesJob`: a storage
    /// that still fails mails the team's admins once.
    pub(crate) async fn store_s3_connection_result(
        &self,
        row: &Record,
        result: Result<(), String>,
    ) -> Result<(), String> {
        let db = &self.0.db;
        let id = row.get("id").and_then(Value::as_i64).unwrap_or(-1);
        let mut email_sent = row.get("unusable_email_sent").and_then(Value::as_bool) == Some(true);
        match &result {
            Ok(()) => email_sent = false,
            Err(reason) if !email_sent => {
                let settings = coolify_db::instance_settings::row(db)
                    .await
                    .map_err(|e| e.to_string())?;
                let on = |k: &str| settings.get(k).and_then(Value::as_bool) == Some(true);
                if on("smtp_enabled") || on("resend_enabled") {
                    let team = row.get("team_id").and_then(Value::as_i64).unwrap_or(-1);
                    let base = notifications::Ctx::load(db).await.base_url;
                    let mail = Mail::S3ConnectionError {
                        name: row
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        reason: reason.clone(),
                        url: format!(
                            "{base}/storages/{}",
                            row.get("uuid").and_then(Value::as_str).unwrap_or_default()
                        ),
                    };
                    let mut sent = true;
                    for address in queries::team_admin_emails(db, team)
                        .await
                        .map_err(|e| e.to_string())?
                    {
                        if let Err(e) = notifications::send_transactional(
                            db,
                            self.0.encrypter.as_ref(),
                            &address,
                            mail.clone(),
                        )
                        .await
                        {
                            sent = false;
                            tracing::warn!(error = %e, "Failed to send S3 connection error notification");
                            break;
                        }
                    }
                    email_sent = sent;
                }
            }
            Err(_) => {}
        }
        queries::save_s3_connection_result(db, id, result.is_ok(), email_sent, Jobs::now())
            .await
            .map_err(|e| e.to_string())
    }

    /// `RegenerateSslCertJob::handle`.
    pub async fn regenerate_ssl_certificates(
        &self,
        team_id: Option<i64>,
        server_id: Option<i64>,
        force_regeneration: bool,
    ) -> Result<(), String> {
        let db = &self.0.db;
        let rows =
            queries::certificates_to_regenerate(db, server_id, force_regeneration, Jobs::now())
                .await
                .map_err(|e| e.to_string())?;
        let mut regenerated: Vec<SslResource> = Vec::new();
        for certificate in rows {
            if !allowed(&format!("server:{}", certificate.server_id)) {
                continue;
            }
            match self.regenerate_one_certificate(&certificate).await {
                Ok(Some(resource)) => regenerated.push(resource),
                Ok(None) => {}
                Err(e) => tracing::error!(error = %e, "Failed to regenerate SSL certificate"),
            }
        }
        if !regenerated.is_empty()
            && let Some(team_id) = team_id
        {
            notify(
                db,
                self.0.encrypter.as_ref(),
                team_id,
                Notification::SslExpiration {
                    resources: regenerated,
                },
            )
            .await;
        }
        Ok(())
    }

    /// The loop of `handle()`. Only databases hold a certificate on a resource in coolify-rs;
    /// `generate_database_certificate` derives the names from the database, which is what
    /// `common_name` and `subject_alternative_names` hold.
    async fn regenerate_one_certificate(
        &self,
        c: &queries::CertificateToRegenerate,
    ) -> Result<Option<SslResource>, String> {
        let db = &self.0.db;
        let Some(row) = servers::find_by_id(db, c.server_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let server = ServerInfo::from_row(&row);
        if parts::ca_certificate(db, c.server_id)
            .await
            .map_err(|e| e.to_string())?
            .is_none()
        {
            tracing::error!(
                server_id = c.server_id,
                "No CA certificate found for server_id"
            );
            return Ok(None);
        }
        let ca = self.ensure_ca_certificate(&server).await?;
        let (Some(morph), Some(id)) = (c.resource_type.as_deref(), c.resource_id) else {
            return Ok(None);
        };
        let database = if morph == dbs::SERVICE_DATABASE_MORPH {
            dbs::service_database_by_id(db, id).await
        } else if let Some(kind) = Kind::ALL.into_iter().find(|k| k.morph() == morph) {
            dbs::find_by_id(db, kind, id).await
        } else {
            return Ok(None);
        }
        .map_err(|e| e.to_string())?;
        let Some(database) = database else {
            return Ok(None);
        };
        self.generate_database_certificate(&database, &server, &ca)
            .await?;
        let env = match database.int("environment_id") {
            Some(e) => lookup::environment(db, e).await,
            None => None,
        };
        Ok(Some(SslResource {
            name: database.str("name").unwrap_or_default().to_owned(),
            uuid: database.uuid.clone(),
            project_uuid: env.as_ref().map(|e| e.project_uuid.clone()),
            environment_uuid: env.as_ref().map(|e| e.environment_uuid.clone()),
        }))
    }

    /// `DeleteResourceJob::deleteBackupFiles()` (v4.7.9, `deleteBackups: true`): deletes the
    /// volume and database backup files of the resource, locally and on S3, with their schedules.
    /// `volume_owners` are the (morph, id) whose persistent and file storages have volume backups,
    /// `database_owners` the databases with backup schedules. A schedule whose files cannot be
    /// deleted does not stop the others; its record goes with the resource, and the team hears
    /// what may remain.
    pub(crate) async fn delete_backup_files(
        &self,
        name: &str,
        environment_id: Option<i64>,
        server: Option<&ServerInfo>,
        volume_owners: &[(&str, i64)],
        database_owners: &[(&str, i64)],
    ) {
        let db = &self.0.db;
        let mut errors: Vec<String> = Vec::new();
        for (morph, id) in volume_owners {
            match coolify_db::resource_ops::volume_backup_schedules_of(db, morph, *id).await {
                Ok(schedules) => {
                    for backup in schedules {
                        if let Err(e) = self
                            .delete_volume_schedule(&backup, server, server.is_some(), true)
                            .await
                        {
                            errors.push(e);
                        }
                    }
                }
                Err(e) => errors.push(e.to_string()),
            }
        }
        for (morph, id) in database_owners {
            match coolify_db::database_pages::scheduled_backups(db, morph, *id).await {
                Ok(schedules) => {
                    for backup in schedules {
                        if let Err(e) = self
                            .delete_scheduled_database_backup(
                                &backup,
                                server,
                                server.is_some(),
                                true,
                            )
                            .await
                        {
                            errors.push(e);
                        }
                    }
                }
                Err(e) => errors.push(e.to_string()),
            }
        }
        if errors.is_empty() {
            return;
        }
        tracing::warn!(resource = name, errors = ?errors, "Backup cleanup failed while deleting resource; continuing with local deletion.");
        let mut unique: Vec<String> = Vec::new();
        for e in errors {
            if !unique.contains(&e) {
                unique.push(e);
            }
        }
        let team = match environment_id {
            Some(id) => lookup::environment(db, id).await.and_then(|e| e.team_id),
            None => None,
        };
        let Some(team_id) = team else {
            return;
        };
        notifications::spawn_team_general(
            db,
            self.0.encrypter.as_ref(),
            team_id,
            backup_cleanup_failed_message(name, &unique.join(" ")),
            false,
        );
    }

    /// `deleteLocalResource()` (v4.7.9): without this, the scheduler keeps running backups of
    /// volumes that no longer exist in Coolify. Only the schedule records go; their files stay.
    pub(crate) async fn delete_volume_backup_schedule_rows(&self, volume_owners: &[(&str, i64)]) {
        let db = &self.0.db;
        for (morph, id) in volume_owners {
            for backup in coolify_db::resource_ops::volume_backup_schedules_of(db, morph, *id)
                .await
                .unwrap_or_default()
            {
                if let Err(e) =
                    coolify_db::volume_backups::delete_schedule(db, parts::id_of(&backup)).await
                {
                    tracing::warn!(error = %e, "volume backup schedule could not be deleted");
                }
            }
        }
    }

    /// The `catch` of `DeleteResourceJob`: the rows go anyway, so the team hears what may remain.
    pub(crate) async fn notify_remote_cleanup_failed(
        &self,
        name: &str,
        environment_id: Option<i64>,
        server_id: i64,
        error: &str,
    ) {
        let db = &self.0.db;
        let team = match environment_id {
            Some(id) => lookup::environment(db, id).await.and_then(|e| e.team_id),
            None => None,
        };
        let (Some(team_id), Some((_, server))) = (team, lookup::server(db, server_id).await) else {
            return;
        };
        notifications::spawn_team_general(
            db,
            self.0.encrypter.as_ref(),
            team_id,
            format!(
                "'{name}' was removed from Coolify, but its Docker resources could not be removed from server '{}' and may still exist there. Error: {}",
                server.name,
                coolify_compat::redact::redact_text(error, &[], &[]),
            ),
            false,
        );
    }

    /// `send_internal_notification($message)`: the root team.
    pub(crate) fn send_internal_notification(&self, message: String) {
        notifications::spawn_team_general(&self.0.db, self.0.encrypter.as_ref(), 0, message, true);
    }

    /// `dispatch(new RegenerateSslCertJob(server_id: ..., force_regeneration: true))`.
    pub fn spawn_regenerate_ssl_certificates(&self, server_id: i64) {
        let jobs = self.clone();
        tokio::spawn(async move {
            if let Err(e) = jobs
                .regenerate_ssl_certificates(None, Some(server_id), true)
                .await
            {
                tracing::warn!(server_id, error = %e, "RegenerateSslCertJob failed");
            }
        });
    }

    /// `CleanupHelperContainersJob::handle`: removes helper containers of finished deployments and
    /// the S3 upload containers (`backup-of-<execution uuid>`) of database backups that are not
    /// running, then the rclone containers that no running backup or import owns. Imports and
    /// file browsers also run in helper containers, so other containers stay.
    pub async fn cleanup_helper_containers(&self, row: &ServerRow) -> Result<(), String> {
        let db = &self.0.db;
        let server = ServerInfo::from_row(row);
        let target = server.target(self).await?;
        let active_transfers = coolify_db::deployment_queue::active_transfer_owners(db)
            .await
            .map_err(|e| e.to_string())?;
        self.remove_orphaned_helper_containers(&target, &active_transfers)
            .await?;
        self.remove_orphaned_rclone_containers(&target, &active_transfers)
            .await;
        Ok(())
    }

    /// `removeOrphanedRcloneContainers($activeTransfers)`: an rclone container has the storage
    /// config with its password or SSH key. It stays until the end of its sleep when a worker
    /// timeout kills the backup or import job before the job removes it.
    async fn remove_orphaned_rclone_containers(
        &self,
        target: &coolify_remote::Target,
        active_transfers: &[String],
    ) {
        let list =
            format!("docker container ps --filter label={RCLONE_LABEL} --format '{{{{json .}}}}'");
        let output = self
            .remote()
            .run_quiet(
                target,
                &[list.as_str()],
                RunOptions::op("server.helper_containers").timeout(Duration::from_secs(30)),
            )
            .await
            .unwrap_or_default();
        let now = chrono::Utc::now();
        for line in output.lines() {
            let Ok(container) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let Some(id) = container
                .get("ID")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let name = container
                .get("Names")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let created_at = container
                .get("CreatedAt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !rclone_container_is_orphaned(name, created_at, active_transfers, now) {
                continue;
            }
            tracing::info!(
                container = %name,
                "CleanupHelperContainersJob - Removing orphaned rclone container"
            );
            let command = format!("docker container rm -f {}", quote(id));
            let _ = self
                .remote()
                .run_quiet(
                    target,
                    &[command.as_str()],
                    RunOptions::op("server.helper_containers").timeout(Duration::from_secs(30)),
                )
                .await;
        }
    }

    /// `removeOrphanedHelperContainers($activeTransfers)`.
    async fn remove_orphaned_helper_containers(
        &self,
        target: &coolify_remote::Target,
        active_transfers: &[String],
    ) -> Result<(), String> {
        let db = &self.0.db;
        let output = self
            .remote()
            .run_quiet(
                target,
                &[HELPER_CONTAINERS_COMMAND],
                RunOptions::op("server.helper_containers").timeout(Duration::from_secs(30)),
            )
            .await
            .unwrap_or_default();
        let containers: Vec<(String, String)> = serde_json::from_str::<Vec<Value>>(&output)
            .unwrap_or_default()
            .iter()
            .filter_map(|c| {
                let id = c
                    .get("ID")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())?;
                let name = c
                    .get("Names")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())?;
                Some((id.to_owned(), name.to_owned()))
            })
            .collect();
        if containers.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = containers.iter().map(|(_, name)| name.clone()).collect();
        let finished = queries::finished_deployment_uuids(db, &names)
            .await
            .map_err(|e| e.to_string())?;
        for (id, name) in containers {
            if !finished.contains(&name) && !is_orphaned_backup_upload(&name, active_transfers) {
                continue;
            }
            tracing::info!(
                container = %name,
                id = %id,
                "CleanupHelperContainersJob - Removing orphaned helper container"
            );
            let command = format!("docker container rm -f {}", quote(&id));
            let _ = self
                .remote()
                .run_quiet(
                    target,
                    &[command.as_str()],
                    RunOptions::op("server.helper_containers").timeout(Duration::from_secs(30)),
                )
                .await;
        }
        Ok(())
    }
}

/// `RcloneTransfer::LABEL`: the label of the rclone containers of backups and imports.
const RCLONE_LABEL: &str = "coolify.type=rclone";

/// `CleanupHelperContainersJob::RCLONE_MIN_AGE_SECONDS`: the job that starts an rclone container
/// creates its execution or activity before it, except a database import, which creates its
/// activity right after it. Younger containers are kept.
const RCLONE_MIN_AGE_SECONDS: i64 = 900;

/// A worker that is killed during the upload never removes its upload container
/// (`backup-of-<execution uuid>`): it is orphaned when that execution is not running.
fn is_orphaned_backup_upload(name: &str, active_transfers: &[String]) -> bool {
    name.strip_prefix("backup-of-")
        .is_some_and(|uuid| !active_transfers.iter().any(|active| active == uuid))
}

/// `belongsToActiveTransfer($containerName, $activeTransfers)`.
fn belongs_to_active_transfer(name: &str, active_transfers: &[String]) -> bool {
    [
        "backup-of-",
        "volume-backup-",
        "volume-upload-",
        "s3-restore-",
        "backup-decompress-",
    ]
    .iter()
    .filter_map(|prefix| name.strip_prefix(prefix))
    .any(|uuid| !uuid.is_empty() && active_transfers.iter().any(|active| active == uuid))
}

/// Whether `removeOrphanedRcloneContainers()` removes a container: it is older than
/// `RCLONE_MIN_AGE_SECONDS` (`created_at` is the `CreatedAt` of `docker ps`, for example
/// `2026-11-03 10:15:00 +0000 UTC`) and no running backup or import owns it. A container whose
/// creation time cannot be read stays.
fn rclone_container_is_orphaned(
    name: &str,
    created_at: &str,
    active_transfers: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    // `Carbon::createFromFormat('Y-m-d H:i:s O', substr($createdAt, 0, 25))`.
    let Some(created) = created_at
        .get(..25)
        .and_then(|text| chrono::DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S %z").ok())
    else {
        return false;
    };
    if created > now - chrono::Duration::seconds(RCLONE_MIN_AGE_SECONDS) {
        return false;
    }
    !belongs_to_active_transfer(name, active_transfers)
}

/// `extractPullRequestId`.
fn pull_request_id(labels: &str) -> Option<i64> {
    static RE: std::sync::LazyLock<Option<Regex>> =
        std::sync::LazyLock::new(|| Regex::new(r"coolify\.pullRequestId=(\d+)").ok());
    RE.as_ref()?.captures(labels)?.get(1)?.as_str().parse().ok()
}

/// `coolify.applicationId=...` or `coolify.applicationUuid=...` of a `docker ps` label list.
fn label_value<'a>(labels: &'a str, key: &str) -> Option<&'a str> {
    labels.split(',').find_map(|part| {
        let (k, v) = part.split_once('=')?;
        (k == key && !v.is_empty()).then_some(v)
    })
}

/// `resolveContainerApplicationId(collect(), $labels)`.
async fn application_id(db: &coolify_db::Db, labels: &str) -> Option<i64> {
    if let Some(uuid) = label_value(labels, "coolify.applicationUuid") {
        return queries::application_id_with_trashed(db, uuid)
            .await
            .ok()
            .flatten();
    }
    label_value(labels, "coolify.applicationId")?.parse().ok()
}

/// `CleanupOrphanedPreviewContainersJob::handle`.
pub(crate) async fn cleanup_orphaned_preview_containers(jobs: &Jobs) -> Result<(), String> {
    let db = &jobs.0.db;
    let rows = servers::all(db).await.map_err(|e| {
        jobs.send_internal_notification(format!(
            "CleanupOrphanedPreviewContainersJob failed with error: {e}"
        ));
        e.to_string()
    })?;
    for row in rows {
        if !allowed(&format!("server:{}", row.id)) {
            continue;
        }
        let server = ServerInfo::from_row(&row);
        if server.has_placeholder_ip() || !server.is_functional() {
            continue;
        }
        let Ok(target) = server.target(jobs).await else {
            continue;
        };
        let output = jobs
            .remote()
            .run_quiet(
                &target,
                &["docker ps -a --filter 'label=coolify.pullRequestId' --format '{{json .}}'"],
                RunOptions::op("server.orphaned_previews").timeout(Duration::from_secs(60)),
            )
            .await
            .unwrap_or_default();
        for line in output.lines() {
            let Ok(container) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let labels = container
                .get("Labels")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(pull_request) = pull_request_id(labels).filter(|id| *id > 0) else {
                continue;
            };
            let Some(application) = application_id(db, labels).await else {
                continue;
            };
            // A soft deleted preview is for `DeleteResourceJob`.
            if queries::preview_exists_with_trashed(db, application, pull_request)
                .await
                .unwrap_or(true)
            {
                continue;
            }
            let name = container
                .get("Names")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if name.is_empty() {
                tracing::warn!(server = %server.uuid, "CleanupOrphanedPreviewContainersJob - Cannot remove container: missing container name");
                continue;
            }
            tracing::info!(container = name, application_id = application, pull_request_id = pull_request, server = %server.uuid, "CleanupOrphanedPreviewContainersJob - Removing orphaned container");
            let command = format!("docker rm -f {}", quote(name));
            let _ = jobs
                .remote()
                .run_quiet(
                    &target,
                    &[command.as_str()],
                    RunOptions::op("server.orphaned_previews").timeout(Duration::from_secs(60)),
                )
                .await;
        }
    }
    Ok(())
}

/// The message of `deleteBackupFiles()` when some backup files remain.
pub(crate) fn backup_cleanup_failed_message(name: &str, errors: &str) -> String {
    format!(
        "'{name}' was removed from Coolify, but some of its backup files could not be deleted and may still exist on the server or on S3. Coolify no longer manages them. Error: {}",
        coolify_compat::redact::redact_text(errors, &[], &[])
    )
}

/// A resource `cleanup:stucked-resources` hands to `DeleteResourceJob` with its default arguments.
#[derive(Debug, Clone, Copy)]
enum Stuck {
    Application(i64),
    Preview(i64),
    Database(Kind, i64),
    Service(i64),
}

async fn delete_stuck(jobs: &Jobs, stuck: Stuck) {
    let db = &jobs.0.db;
    match stuck {
        Stuck::Application(id) => match apps::find_with_trashed(db, id).await {
            Ok(Some(a)) => drop(jobs.spawn_application_delete(a, true, true, true, false)),
            // Without an environment there is no team or server to clean up on.
            Ok(None) => {
                let _ = apps::force_delete(db, id, Jobs::now()).await;
            }
            Err(e) => tracing::warn!(id, error = %e, "cleanup:stucked-resources"),
        },
        Stuck::Preview(id) => jobs.delete_stuck_preview(id).await,
        Stuck::Database(kind, id) => match dbs::find_with_trashed(db, kind, id).await {
            Ok(Some(d)) => drop(jobs.spawn_database_delete(d, true, true, true, false)),
            Ok(None) => {
                let sql = format!("DELETE FROM {} WHERE id = $1", kind.table());
                let _ = queries::delete_by_id(db, &sql, id).await;
            }
            Err(e) => tracing::warn!(id, error = %e, "cleanup:stucked-resources"),
        },
        Stuck::Service(id) => match svc::find_trashed(db, id).await {
            Ok(Some(s)) => drop(jobs.spawn_service_delete(s, true, true, true, false)),
            Ok(None) => {
                let _ = svc::force_delete(db, id).await;
            }
            Err(e) => tracing::warn!(id, error = %e, "cleanup:stucked-resources"),
        },
    }
}

impl Jobs {
    /// `DeleteResourceJob::dispatch($applicationPreview)`.
    async fn delete_stuck_preview(&self, id: i64) {
        let db = &self.0.db;
        let row: Option<(i64, i64)> = sqlx::query_as(
            "SELECT application_id, pull_request_id FROM application_previews WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(db.pool())
        .await
        .ok()
        .flatten();
        let Some((application_id, pull_request_id)) = row else {
            return;
        };
        match apps::find_by_id(db, application_id).await {
            Ok(Some(a)) => {
                self.cleanup_preview_deployment(&a, pull_request_id, id)
                    .await;
            }
            // The application is gone: nothing can be reached for this preview.
            _ => {
                let _ =
                    queries::delete_by_id(db, "DELETE FROM application_previews WHERE id = $1", id)
                        .await;
            }
        }
    }
}

/// Runs one query of the command; a failure is logged and the next one goes on, as its `try`s do.
async fn stuck_ids(jobs: &Jobs, sql: &str) -> Vec<i64> {
    match queries::ids(&jobs.0.db, sql).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(error = %e, "cleanup:stucked-resources");
            Vec::new()
        }
    }
}

/// The server chain of `destination.server`, as a condition on the alias `d`.
const WITHOUT_SERVER: &str = "NOT EXISTS (SELECT 1 FROM environments e WHERE e.id = d.environment_id) \
    OR NOT ( \
      (d.destination_type = 'App\\Models\\StandaloneDocker' AND EXISTS (SELECT 1 FROM standalone_dockers x JOIN servers s ON s.id = x.server_id WHERE x.id = d.destination_id)) \
      OR (d.destination_type = 'App\\Models\\SwarmDocker' AND EXISTS (SELECT 1 FROM swarm_dockers x JOIN servers s ON s.id = x.server_id WHERE x.id = d.destination_id)))";

/// `CleanupStuckedResources::cleanup_stucked_resources`. Nothing here runs for a key filter that does
/// not name it, because the whole job is `kernel:cleanup:stucked-resources`.
pub(crate) async fn cleanup_stucked_resources(jobs: &Jobs) {
    let db = &jobs.0.db;
    // Teams without members and servers go with what they own (`deleteOwnedRecords`).
    for id in stuck_ids(
        jobs,
        "SELECT t.id FROM teams t WHERE t.id <> 0 \
         AND NOT EXISTS (SELECT 1 FROM team_user u WHERE u.team_id = t.id) \
         AND NOT EXISTS (SELECT 1 FROM servers s WHERE s.team_id = t.id) ORDER BY t.id",
    )
    .await
    {
        if let Err(e) = queries::delete_team_and_owned_records(db, id).await {
            tracing::warn!(team_id = id, error = %e, "cleanup:stucked-resources");
        }
    }
    // Functional servers: `CleanupHelperContainersJob::dispatch($server)`.
    if let Ok(rows) = servers::all(db).await {
        for row in rows {
            if allowed(&format!("server:{}", row.id)) && ServerInfo::from_row(&row).is_functional()
            {
                let jobs = jobs.clone();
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
    // v4.7.9: only servers deleted over 24 hours ago. A newer deleted server can still wait for
    // its queued `DeleteServer` job, which knows whether to remove the containers.
    for id in stuck_ids(
        jobs,
        "SELECT id FROM servers WHERE deleted_at IS NOT NULL \
         AND deleted_at < (now() AT TIME ZONE 'UTC') - interval '24 hours' ORDER BY id",
    )
    .await
    {
        // `DeleteServer::run($server->id, removeResourcesFromServer: false)`: deletes its
        // resources from Coolify first. The containers stay, because the choice made at the delete
        // is not known.
        match servers::find_by_id_with_trashed(db, id).await {
            Ok(Some(row)) => {
                tracing::info!(server = %row.uuid, "Force deleting stuck server");
                if let Err(e) = jobs
                    .delete_server(row, crate::cloud::DeleteFrom::default(), false)
                    .await
                {
                    tracing::warn!(server_id = id, error = %e, "Error in cleaning stuck servers");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(server_id = id, error = %e, "Error in cleaning stuck servers"),
        }
    }
    // Queue rows of an application that is gone (`Application::find` skips trashed ones).
    for id in stuck_ids(
        jobs,
        "SELECT q.id FROM application_deployment_queues q WHERE NOT EXISTS ( \
           SELECT 1 FROM applications a WHERE a.id::text = q.application_id AND a.deleted_at IS NULL) ORDER BY q.id",
    )
    .await
    {
        let _ = queries::delete_by_id(db, "DELETE FROM application_deployment_queues WHERE id = $1", id).await;
    }
    for id in stuck_ids(
        jobs,
        "SELECT id FROM applications WHERE deleted_at IS NOT NULL ORDER BY id",
    )
    .await
    {
        delete_stuck(jobs, Stuck::Application(id)).await;
    }
    for id in stuck_ids(
        jobs,
        "SELECT p.id FROM application_previews p WHERE p.deleted_at IS NOT NULL \
         OR NOT EXISTS (SELECT 1 FROM applications a WHERE a.id = p.application_id AND a.deleted_at IS NULL) ORDER BY p.id",
    )
    .await
    {
        delete_stuck(jobs, Stuck::Preview(id)).await;
    }
    for kind in Kind::ALL {
        let sql = format!(
            "SELECT id FROM {} WHERE deleted_at IS NOT NULL ORDER BY id",
            kind.table()
        );
        for id in stuck_ids(jobs, &sql).await {
            delete_stuck(jobs, Stuck::Database(kind, id)).await;
        }
    }
    for id in stuck_ids(
        jobs,
        "SELECT id FROM services WHERE deleted_at IS NOT NULL ORDER BY id",
    )
    .await
    {
        delete_stuck(jobs, Stuck::Service(id)).await;
    }
    for (select, delete) in [
        (
            "SELECT id FROM service_applications WHERE deleted_at IS NOT NULL ORDER BY id",
            "DELETE FROM service_applications WHERE id = $1",
        ),
        (
            "SELECT id FROM service_databases WHERE deleted_at IS NOT NULL ORDER BY id",
            "DELETE FROM service_databases WHERE id = $1",
        ),
        (
            "SELECT t.id FROM scheduled_tasks t WHERE (t.application_id IS NULL AND t.service_id IS NULL) \
             OR (t.application_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM applications a WHERE a.id = t.application_id AND a.deleted_at IS NULL)) \
             OR (t.service_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM services s WHERE s.id = t.service_id AND s.deleted_at IS NULL)) ORDER BY t.id",
            "DELETE FROM scheduled_tasks WHERE id = $1",
        ),
        (
            "SELECT x.id FROM service_applications x WHERE NOT EXISTS (SELECT 1 FROM services s WHERE s.id = x.service_id AND s.deleted_at IS NULL) ORDER BY x.id",
            "DELETE FROM service_applications WHERE id = $1",
        ),
        (
            "SELECT x.id FROM service_databases x WHERE NOT EXISTS (SELECT 1 FROM services s WHERE s.id = x.service_id AND s.deleted_at IS NULL) ORDER BY x.id",
            "DELETE FROM service_databases WHERE id = $1",
        ),
    ] {
        for id in stuck_ids(jobs, select).await {
            let _ = queries::delete_by_id(db, delete, id).await;
        }
    }
    // `$scheduled_backup->server()` is null.
    if let Ok(rows) =
        sqlx::query_scalar::<_, i64>("SELECT id FROM scheduled_database_backups ORDER BY id")
            .fetch_all(db.pool())
            .await
    {
        for id in rows {
            let Ok(Some(backup)) = parts::backup_by_id(db, id).await else {
                continue;
            };
            let server = match jobs.backup_database(&backup).await {
                Some(database) => jobs.server_for(&database).await.ok(),
                None => None,
            };
            if server.is_none() {
                let _ = parts::delete_backup(db, id).await;
            }
        }
    }
    // Resources that are not attached to an environment, a destination or a server.
    let unattached = |table: &str| {
        format!(
            "SELECT d.id FROM {table} d WHERE d.deleted_at IS NULL AND d.id <> 0 AND ({WITHOUT_SERVER}) ORDER BY d.id"
        )
    };
    for id in stuck_ids(jobs, &unattached("applications")).await {
        delete_stuck(jobs, Stuck::Application(id)).await;
    }
    for kind in [
        Kind::Postgresql,
        Kind::Redis,
        Kind::Mongodb,
        Kind::Mysql,
        Kind::Mariadb,
    ] {
        for id in stuck_ids(jobs, &unattached(kind.table())).await {
            delete_stuck(jobs, Stuck::Database(kind, id)).await;
        }
    }
    for id in stuck_ids(jobs, &unattached("services")).await {
        delete_stuck(jobs, Stuck::Service(id)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `CleanupHelperContainersJob`: the upload container of a backup that is not running goes;
    /// one of a running backup and containers with other names stay.
    #[test]
    fn orphaned_backup_upload_containers_are_removed() {
        let active = vec!["running-uuid".to_owned()];
        assert!(is_orphaned_backup_upload("backup-of-dead-uuid", &active));
        assert!(!is_orphaned_backup_upload(
            "backup-of-running-uuid",
            &active
        ));
        assert!(!is_orphaned_backup_upload("s3-restore-dead-uuid", &active));
        assert!(!is_orphaned_backup_upload("abc123", &active));
    }

    /// An rclone container is removed only when it is older than 15 minutes and no running
    /// backup or import owns it.
    #[test]
    fn orphaned_rclone_containers_are_removed_after_fifteen_minutes() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-03T10:30:00Z")
            .unwrap_or_default()
            .with_timezone(&chrono::Utc);
        let active = vec!["running-uuid".to_owned()];
        let old = "2026-11-03 10:00:00 +0000 UTC";
        let young = "2026-11-03 10:20:00 +0000 UTC";
        assert!(rclone_container_is_orphaned(
            "volume-upload-dead-uuid",
            old,
            &active,
            now
        ));
        assert!(!rclone_container_is_orphaned(
            "volume-upload-dead-uuid",
            young,
            &active,
            now
        ));
        for prefix in [
            "backup-of-",
            "volume-backup-",
            "volume-upload-",
            "s3-restore-",
            "backup-decompress-",
        ] {
            let name = format!("{prefix}running-uuid");
            assert!(
                !rclone_container_is_orphaned(&name, old, &active, now),
                "{name}"
            );
        }
        // Another time zone is read with its offset: 12:00 +0200 is 10:00 UTC.
        assert!(rclone_container_is_orphaned(
            "other",
            "2026-11-03 12:00:00 +0200 CEST",
            &active,
            now
        ));
        // A creation time that cannot be read keeps the container.
        assert!(!rclone_container_is_orphaned("other", "", &active, now));
        assert!(!rclone_container_is_orphaned(
            "other",
            "yesterday",
            &active,
            now
        ));
    }

    #[test]
    fn labels_of_docker_ps() {
        let labels = "coolify.applicationId=12,coolify.pullRequestId=34,other=x";
        assert_eq!(pull_request_id(labels), Some(34));
        assert_eq!(label_value(labels, "coolify.applicationId"), Some("12"));
        assert_eq!(label_value(labels, "coolify.applicationUuid"), None);
        assert_eq!(pull_request_id("a=b"), None);
    }
}
