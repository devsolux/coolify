//! Server work of the service pages: `LocalFileVolume::loadStorageOnServer`,
//! `validateComposeFile`, the TCP proxy of a service database and `StopService` with cleanup.

use coolify_compat::yaml::{Key, PhpValue};
use coolify_db::services::{self as svc, ServiceRow, SubRow};
use coolify_remote::{RunOptions, Target, shell::quote};
use serde_json::Value;

use crate::Jobs;
use crate::compose_parser::validate;
use crate::databases::common::b64;
use crate::databases::proxy;
use crate::services::storage::{is_admin_controlled, normalize_unix_path, resolved_fs_path};
use crate::services::workdir;

/// `LocalFileVolume::MAX_CONTENT_SIZE`.
pub const MAX_CONTENT_SIZE: usize = 5_242_880;
/// `LocalFileVolume::BINARY_PLACEHOLDER`.
pub const BINARY_PLACEHOLDER: &str = "[binary file]";
/// `LocalFileVolume::TOO_LARGE_PLACEHOLDER`.
pub const TOO_LARGE_PLACEHOLDER: &str = "[file too large to display]";

fn is_key(k: &Key, name: &str) -> bool {
    matches!(k, Key::Str(s) if s == name)
}

/// `stripCoolifyCustomFields($yamlCompose)`.
fn strip_custom_fields(yaml: &mut PhpValue) {
    let PhpValue::Array(top) = yaml else { return };
    let Some(services) = top.iter_mut().find(|(k, _)| is_key(k, "services")) else {
        return;
    };
    let PhpValue::Array(services) = &mut services.1 else {
        return;
    };
    for (_, service) in services.iter_mut() {
        let PhpValue::Array(service) = service else {
            continue;
        };
        service.retain(|(k, _)| !is_key(k, "exclude_from_hc"));
        let Some((_, PhpValue::Array(volumes))) =
            service.iter_mut().find(|(k, _)| is_key(k, "volumes"))
        else {
            continue;
        };
        for (_, volume) in volumes.iter_mut() {
            if let PhpValue::Array(v) = volume {
                v.retain(|(k, _)| {
                    !["content", "isDirectory", "is_directory"]
                        .iter()
                        .any(|n| is_key(k, n))
                });
            }
        }
    }
}

impl Jobs {
    /// `checkComposeFileOnServer($compose, $server, $projectDirectory)` (v4.7.9, 86286a03c): checks
    /// a Compose file with `docker compose config` on the server. The file goes to the command on
    /// its input (here through `base64 -d`), so no temporary file is written. Relative paths (such
    /// as `extends.file`) resolve in `project_directory`, as in the deployment. The error carries
    /// the exit code of the check (255: SSH failure).
    pub async fn check_compose_file_on_server(
        &self,
        compose: &str,
        target: &Target,
        project_directory: Option<&str>,
    ) -> Result<(), coolify_remote::RemoteError> {
        let mut yaml = validate::parse_docker_compose_yaml(compose).map_err(|e| {
            coolify_remote::RemoteError {
                message: e.message(),
                code: None,
            }
        })?;
        strip_custom_fields(&mut yaml);
        let encoded = b64(&coolify_compat::yaml::dump_with_indent(&yaml, 10, 2));
        let project = project_directory
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!("--project-directory {} ", quote(d)))
            .unwrap_or_default();
        let sudo = if target.is_non_root() { "sudo " } else { "" };
        let command = format!(
            "echo {encoded} | base64 -d | {sudo}docker compose {project}-f - config --no-interpolate --no-path-resolution -q"
        );
        self.remote()
            .run(
                target,
                &[command.as_str()],
                RunOptions::op("service.validate").no_sudo(),
            )
            .await
            .map(|_| ())
    }

    /// `validateComposeFile($compose, $server, $projectDirectory)` (v4.7.9): `Ok`, or the error of
    /// `checkComposeFileOnServer()`.
    pub async fn validate_compose_file(&self, s: &ServiceRow, compose: &str) -> Result<(), String> {
        let (_, target) = self.service_target(s).await?;
        self.check_compose_file_on_server(compose, &target, Some(&workdir(&s.uuid)))
            .await
            .map_err(|e| e.message)
    }

    /// `Service::ensureDockerComposeAccepted()` (v4.7.9, 86286a03c): Docker Compose must accept the
    /// generated file, or the next deployment fails with the old containers still running. The
    /// check is best effort: it is skipped when the server is not reachable or the SSH connection
    /// fails, so the file can still be edited. `Err` is the `ComposeRejectedException` message.
    pub async fn ensure_docker_compose_accepted(&self, s: &ServiceRow) -> Result<(), String> {
        let Ok((server, target)) = self.service_target(s).await else {
            return Ok(());
        };
        if !server.is_functional() {
            return Ok(());
        }
        let compose = s.str("docker_compose").unwrap_or_default();
        match self
            .check_compose_file_on_server(compose, &target, Some(&workdir(&s.uuid)))
            .await
        {
            // Only an exit code of the remote command is a rejection: 255 is an SSH failure, 124 a
            // timeout.
            Err(e) if e.code.is_some_and(|c| ![0, 124, 255].contains(&c)) => Err(format!(
                "Docker Compose rejected the file, so Coolify did not save it.\n{}",
                e.message
            )),
            _ => Ok(()),
        }
    }

    /// `LocalFileVolume::loadStorageOnServer()` for a mount of a service part.
    pub async fn load_service_storage(
        &self,
        s: &ServiceRow,
        target: &Target,
        id: i64,
    ) -> Result<(), String> {
        let enc = self
            .0
            .encrypter
            .as_ref()
            .ok_or("No application encryption key has been specified.")?;
        let row = svc::file_storage_by_id(&self.0.db, id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Storage not found.")?;
        let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or_default();
        if row
            .get("is_host_file")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(());
        }
        let dir = workdir(&s.uuid);
        let mut path = resolved_fs_path(text("fs_path"), &dir);
        if !is_admin_controlled(
            s.str("docker_compose_raw"),
            text("fs_path"),
            text("mount_path"),
            &dir,
        ) {
            path = normalize_unix_path(&path)?;
        }
        validate::validate_shell_safe_path(&path, "storage path")?;
        let escaped = quote(&path);
        let probe = format!("test -f {escaped} && echo OK || echo NOK");
        let is_file = self
            .remote()
            .run(target, &[probe.as_str()], RunOptions::op("service.storage"))
            .await
            .map_err(|e| e.message)?
            .unwrap_or_default();
        if is_file.trim() != "OK" {
            return Ok(());
        }
        let stat = format!("stat -c%s {escaped} 2>/dev/null");
        let size = self
            .remote()
            .run_quiet(target, &[stat.as_str()], RunOptions::op("service.storage"))
            .await
            .unwrap_or_default();
        let content = if size.trim().parse::<usize>().unwrap_or(0) > MAX_CONTENT_SIZE {
            TOO_LARGE_PLACEHOLDER.to_owned()
        } else {
            let read = format!("head -c {} {escaped}", MAX_CONTENT_SIZE + 1);
            let c = self
                .remote()
                .run_quiet(target, &[read.as_str()], RunOptions::op("service.storage"))
                .await
                .unwrap_or_default();
            if c.len() > MAX_CONTENT_SIZE {
                TOO_LARGE_PLACEHOLDER.to_owned()
            } else if c
                .chars()
                .any(|ch| matches!(ch, '\0'..='\x08' | '\x0E'..='\x1F' | '\x7F'))
            {
                BINARY_PLACEHOLDER.to_owned()
            } else {
                c
            }
        };
        svc::storage_update(
            &self.0.db,
            "local_file_volumes",
            id,
            &[
                (
                    "content",
                    coolify_db::servers::ColumnValue::Text(Some(enc.encrypt_string(&content))),
                ),
                (
                    "is_directory",
                    coolify_db::servers::ColumnValue::Bool(false),
                ),
            ],
            Jobs::now(),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// `StartDatabaseProxy::handle` with a `ServiceDatabase`.
    pub async fn start_service_database_proxy(
        &self,
        s: &ServiceRow,
        sub: &SubRow,
        database_type: &str,
    ) -> Result<(), String> {
        let internal = match database_type {
            "standalone-mariadb" | "standalone-mysql" => 3306,
            "standalone-postgresql" | "standalone-supabase/postgres" => 5432,
            "standalone-redis" | "standalone-keydb" | "standalone-dragonfly" => 6379,
            "standalone-clickhouse" => 9000,
            "standalone-mongodb" => 27017,
            other => return Err(format!("Unsupported database type: {other}")),
        };
        let (_, t) = self.service_target(s).await?;
        let network = s.uuid.clone();
        let container = format!("{}-{}", sub.name, s.uuid);
        let port = sub.int("public_port").unwrap_or_default();
        let dir = proxy::proxy_dir(&sub.uuid);
        let name = format!("{}-proxy", sub.uuid);
        let inspect = format!(
            "docker network inspect {} --format '{{{{.EnableIPv6}}}}'",
            quote(&network)
        );
        let ipv6 = self
            .remote()
            .run_quiet(&t, &[inspect.as_str()], RunOptions::op("database.proxy"))
            .await
            .unwrap_or_default();
        let conf = proxy::nginx_conf(
            &container,
            internal,
            port,
            sub.int("public_port_timeout"),
            ipv6.trim() == "true",
        );
        let compose = proxy::proxy_compose(&sub.uuid, port, &network);
        let commands = [
            format!("mkdir -p {dir}"),
            format!(
                "echo '{}' | base64 -d | tee {dir}/nginx.conf > /dev/null",
                b64(&conf)
            ),
            format!(
                "echo '{}' | base64 -d | tee {dir}/docker-compose.yaml > /dev/null",
                b64(&compose)
            ),
            format!("docker compose --project-directory {dir} -f {dir}/docker-compose.yaml pull"),
            // Remove the old proxy only after the pull, so a failed pull keeps it running.
            proxy::docker_remove_command(&name),
            format!("docker compose --project-directory {dir} -f {dir}/docker-compose.yaml up -d"),
        ];
        let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
        self.remote()
            .run(&t, &refs, RunOptions::op("database.proxy"))
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    }

    /// `StopDatabaseProxy::handle` with a `ServiceDatabase`.
    pub async fn stop_service_database_proxy(
        &self,
        s: &ServiceRow,
        sub: &SubRow,
    ) -> Result<(), String> {
        let (_, t) = self.service_target(s).await?;
        let command = proxy::docker_remove_command(&format!("{}-proxy", sub.uuid));
        self.remote()
            .run(&t, &[command.as_str()], RunOptions::op("database.proxy"))
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    }

    /// `DeleteService::removeSubresourceContainer`: true when the container was removed.
    pub async fn remove_sub_container(&self, s: &ServiceRow, sub: &SubRow) -> bool {
        let Ok((server, target)) = self.service_target(s).await else {
            return false;
        };
        if !server.is_functional() {
            return false;
        }
        let name = quote(&format!("{}-{}", sub.name, s.uuid));
        let stop = format!("docker rm -f {name}");
        self.remote()
            .run(&target, &[stop.as_str()], RunOptions::op("service.stop"))
            .await
            .is_ok()
    }

    /// `StopService::dispatch($service, false, $dockerCleanup)`.
    pub fn spawn_service_stop_with(&self, s: ServiceRow, cleanup: bool) {
        let jobs = self.clone();
        tokio::spawn(async move {
            jobs.stop_service(&s, false).await;
            if cleanup && let Some(id) = s.server_id() {
                // `CleanupDocker::dispatchAfterStop`: skipped while the last run is recent.
                if let Ok(Some(row)) = coolify_db::servers::find_by_id(&jobs.0.db, id).await {
                    jobs.spawn_cleanup_after_stop(id, row.uuid);
                }
            }
        });
    }
}
