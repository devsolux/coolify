//! `CheckForUpdatesJob`, `UpdateCoolifyJob`, `UpdateCoolify` and `CoolifyUpgradeStatus`, for this
//! project's releases (ADR 0020). There are two channels: Stable, the newest published release of
//! the installation's release source ([`release`]), and Custom image, a tag of the configured image
//! that an admin installs by hand. Without a release source, updates are off.

use chrono::Timelike;
use coolify_compat::cron_expression::{in_zone, time_zone};
use std::cmp::Ordering;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::Jobs;
use crate::server_ops::{Srv, helper_version, shell_arg, version_compare};

pub mod auto_update;
pub mod release;

use release::{Release, Source, UpdateConfig};

/// `CoolifyUpgradeStatus::FILE`.
pub const STATUS_FILE: &str = "/data/coolify/source/.upgrade-status";
/// `CoolifyUpgradeStatus::LOCK_FILE`: `upgrade.sh` holds this lock while it writes a status, so
/// an error write cannot interleave with it.
pub const STATUS_LOCK_FILE: &str = "/data/coolify/source/.upgrade-status.lock";
/// `CoolifyUpgradeStatus::STALE_AFTER_MINUTES`.
const STALE_AFTER_MINUTES: i64 = 10;
/// `CoolifyUpgradeStatus::RUNNING_LOCK_EXPIRES_AFTER_MINUTES`.
const RUNNING_LOCK_EXPIRES_AFTER_MINUTES: i64 = 15;
/// Where the verified `upgrade.sh` waits until the upgrade starts.
const STAGED_SCRIPT: &str = "/data/coolify/source/.upgrade.sh.download";

/// The update channels.
pub const CHANNELS: [&str; 2] = ["stable", "custom"];

/// `update_channel` and `update_custom_tag` of the instance settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateChannel {
    /// `stable` or `custom`.
    pub channel: String,
    pub custom_tag: Option<String>,
}

impl Default for UpdateChannel {
    fn default() -> Self {
        Self {
            channel: "stable".to_owned(),
            custom_tag: None,
        }
    }
}

impl UpdateChannel {
    /// Any stored channel other than `custom` (Coolify's `preview` and `nightly`, an unknown
    /// value, none) is Stable. `previous_update_channel` is not read: there is no less stable
    /// channel to come back from.
    pub fn from_settings(row: &serde_json::Map<String, Value>) -> Self {
        let text = |k: &str| {
            row.get(k)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let custom = text("update_channel").as_deref() == Some("custom");
        Self {
            channel: if custom { "custom" } else { "stable" }.to_owned(),
            custom_tag: text("update_custom_tag"),
        }
    }

    pub async fn load(db: &coolify_db::Db) -> Self {
        let row: Option<Value> =
            sqlx::query_scalar("SELECT to_jsonb(s) FROM instance_settings s WHERE id = 0")
                .fetch_optional(db.pool())
                .await
                .ok()
                .flatten();
        row.as_ref()
            .and_then(Value::as_object)
            .map(Self::from_settings)
            .unwrap_or_default()
    }

    pub fn is_custom(&self) -> bool {
        self.channel == "custom"
    }
}

/// A tag of the configured image, the only thing the Custom image form takes: never an image
/// name, a registry or an address.
pub fn valid_custom_tag(tag: &str) -> bool {
    let mut chars = tag.chars();
    tag.chars().count() <= 128
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Why an installation without a release source cannot upgrade.
pub fn no_source_message() -> String {
    "This installation has no release source, so updates are off. Set COOLIFY_RS_CDN in /data/coolify/source/.env (the installer sets it), then restart Coolify.".to_owned()
}

/// `CheckForUpdatesJob::handle`: resolves the Stable release, keeps it for the badge, and sets
/// `new_version_available`. A failed lookup leaves the flag as it was.
pub async fn check_release(
    db: &coolify_db::Db,
    source: &Source,
    current: &str,
) -> Result<Release, String> {
    let resolved = release::resolve_stable(source).await?;
    release::save(&release::cache_path(), &resolved);
    let settings = UpdateChannel::load(db).await;
    // A custom image is installed by hand only.
    let newer = !settings.is_custom() && resolved.is_newer_than(current);
    sqlx::query(
        "UPDATE instance_settings SET new_version_available = $1, updated_at = $2 WHERE id = 0",
    )
    .bind(newer)
    .bind(Utc::now().naive_utc())
    .execute(db.pool())
    .await
    .map_err(|e| e.to_string())?;
    Ok(resolved)
}

/// `CoolifyUpgradeStatus::isRunning`.
pub fn is_running(content: &str, now: DateTime<Utc>) -> bool {
    let parts: Vec<&str> = content.trim().split('|').collect();
    if parts.len() < 3 || !["1", "2", "3", "4", "5"].contains(&parts[0]) {
        return false;
    }
    DateTime::parse_from_rfc3339(parts[2].trim()).is_ok_and(|at| {
        (now - at.with_timezone(&Utc)).num_minutes() <= RUNNING_LOCK_EXPIRES_AFTER_MINUTES
    })
}

/// `CoolifyUpgradeStatus::fromFile`.
pub fn status_from_file(content: &str, running: &str, target: &str, now: DateTime<Utc>) -> Value {
    let none = json!({"status": "none", "running_version": running, "target_version": target});
    let content = content.trim();
    let parts: Vec<&str> = content.split('|').collect();
    if parts.len() < 3 {
        return none;
    }
    let Ok(at) = DateTime::parse_from_rfc3339(parts[2].trim()) else {
        return none;
    };
    if (now - at.with_timezone(&Utc)).num_minutes() > STALE_AFTER_MINUTES {
        return none;
    }
    let (step, message) = (parts[0], parts[1]);
    if step == "error" {
        return json!({"status": "error", "step": 0, "message": message, "running_version": running, "target_version": target});
    }
    let step: i64 = step.parse().unwrap_or(0);
    let reached = has_reached_target_version(running, target);
    if step >= 6 && !reached {
        return json!({
            "status": "in_progress",
            "step": step,
            "message": format!("Waiting for Coolify {target} to come online..."),
            "running_version": running,
            "target_version": target,
        });
    }
    json!({
        "status": if step >= 6 { "complete" } else { "in_progress" },
        "step": step,
        "message": message,
        "running_version": running,
        "target_version": target,
    })
}

/// `CoolifyUpgradeStatus::hasReachedTargetVersion`: an image tag that is not a version
/// counts as reached.
pub fn has_reached_target_version(running: &str, target: &str) -> bool {
    if running.is_empty() || target.is_empty() {
        return false;
    }
    // `preg_match('/^\d+\.\d+/', $targetVersion)`.
    let is_version = {
        let mut parts = target.splitn(3, '.');
        let numeric = |p: Option<&str>| {
            p.is_some_and(|p| p.chars().next().is_some_and(|c| c.is_ascii_digit()))
        };
        let first = parts.next();
        first.is_some_and(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_digit()))
            && numeric(parts.next())
    };
    !is_version || version_compare(running, target) != Ordering::Less
}

/// `CoolifyUpgradeStatus::compareAndWriteCommand($expected, $line)`: a shell command that writes
/// `line` to the status file only if the file still contains `expected`. It holds the lock that
/// `upgrade.sh` takes for its status writes, if `flock` is available.
pub fn compare_and_write_command(expected: &str, line: &str) -> String {
    use base64::Engine as _;
    let b64 = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
    let script = concat!(
        "if command -v flock >/dev/null 2>&1; then exec 9>\"$2\"; flock -w 10 9 || exit 1; fi; ",
        "if [ \"$(cat \"$1\" 2>/dev/null)\" = \"$(printf %s \"$3\" | base64 -d)\" ]; then printf %s \"$4\" | base64 -d > \"$1\"; echo >> \"$1\"; fi"
    );
    format!(
        "sh -c {} _ {} {} {} {}",
        shell_arg(script),
        shell_arg(STATUS_FILE),
        shell_arg(STATUS_LOCK_FILE),
        shell_arg(&b64(expected.trim())),
        shell_arg(&b64(line)),
    )
}

/// The line `writeError()` writes: `error|<message without separators>|<ISO 8601 time>`.
pub fn error_status_line(message: &str, now: DateTime<Utc>) -> String {
    // `trim(preg_replace('/[|\r\n]+/', ' ', $message))`.
    let mut clean = String::with_capacity(message.len());
    let mut in_run = false;
    for c in message.chars() {
        if matches!(c, '|' | '\r' | '\n') {
            if !in_run {
                clean.push(' ');
            }
            in_run = true;
        } else {
            clean.push(c);
            in_run = false;
        }
    }
    format!(
        "error|{}|{}",
        clean.trim(),
        now.format("%Y-%m-%dT%H:%M:%S+00:00")
    )
}

/// `CoolifyUpgradeStatus::writeError($server, $message)`: writes an error that stopped an upgrade
/// before the upgrade script started, so the upgrade modal shows it. Does nothing while an
/// upgrade script runs, because the error then belongs to this attempt only. The write happens
/// only if the status file did not change after the read, so a status that an upgrade script
/// wrote in the meantime is kept.
pub async fn write_error(jobs: &Jobs, message: &str) -> Result<(), String> {
    let srv = Srv::load(jobs, 0).await?;
    let current = srv
        .run_quiet(
            &[format!("cat {STATUS_FILE} 2>/dev/null || true")],
            "upgrade-status",
        )
        .await
        .unwrap_or_default();
    let now = Utc::now();
    if is_running(&current, now) {
        return Ok(());
    }
    let command = compare_and_write_command(&current, &error_status_line(message, now));
    // `instant_remote_process(..., throwError: false)`.
    let _ = srv.run_quiet(&[command], "upgrade-status").await;
    Ok(())
}

/// `Upgrade::getUpgradeStatus`, read from the server.
pub async fn upgrade_status(jobs: &Jobs, running: &str, target: &str) -> Value {
    let Ok(srv) = Srv::load(jobs, 0).await else {
        return json!({"status": "none"});
    };
    let content = srv
        .run_quiet(
            &[format!("cat {STATUS_FILE} 2>/dev/null || echo ''")],
            "upgrade-status",
        )
        .await
        .unwrap_or_default();
    status_from_file(&content, running, target, Utc::now())
}

/// The exception of `UpdateCoolify::backupDatabase` when the backup did not succeed. `reason` is
/// the message of the backup execution.
fn backup_failed_message(reason: Option<&str>) -> String {
    let reason = reason
        .filter(|r| !r.is_empty() && *r != "0")
        .map(|r| format!(" Error: {r}"))
        .unwrap_or_default();
    format!(
        "The database backup failed, so the update was not started.{reason} You can turn off \"Backup before update\" in Settings > Backup to update without a backup."
    )
}

/// `UpdateCoolify::backupDatabase`: the instance database's backup schedule, when there is one
/// and it is enabled. `upgrade.sh` always takes its own dump as well.
async fn backup_database(jobs: &Jobs) -> Result<(), String> {
    let db = jobs.0.db.pool();
    let enabled: bool = sqlx::query_scalar(
        "SELECT COALESCE(is_backup_before_update_enabled, false) FROM instance_settings WHERE id = 0",
    )
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    // `! $backup?->enabled`: the first schedule, when it is enabled.
    let backup: Option<(i64, Option<bool>)> = sqlx::query_as(
        "SELECT id, enabled FROM scheduled_database_backups \
         WHERE database_id = 0 AND database_type = 'App\\Models\\StandalonePostgresql' ORDER BY id LIMIT 1",
    )
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    let Some((backup, _)) = backup.filter(|(_, on)| enabled && *on == Some(true)) else {
        return Ok(());
    };
    // `$job->beforeUpdate = true`: the notifications name the update as the trigger.
    jobs.run_database_backup_before_update(backup).await;
    let execution: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT status::text, message::text FROM scheduled_database_backup_executions \
         WHERE scheduled_database_backup_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(backup)
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    let (status, message) = execution.unwrap_or_default();
    if status.as_deref() == Some("success") {
        Ok(())
    } else {
        Err(backup_failed_message(message.as_deref()))
    }
}

/// Why `UpdateCoolify::handle` did not start an upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// `UpgradeAlreadyRunningException`: another upgrade script is still running. This is not a
    /// failure of the running upgrade.
    AlreadyRunning(String),
    Failed(String),
}

impl UpdateError {
    pub fn message(&self) -> &str {
        match self {
            UpdateError::AlreadyRunning(m) | UpdateError::Failed(m) => m,
        }
    }
}

impl From<String> for UpdateError {
    fn from(message: String) -> Self {
        UpdateError::Failed(message)
    }
}

/// The message of `UpgradeAlreadyRunningException`.
fn already_running_message() -> String {
    format!(
        "Another Coolify upgrade is already running. Wait for it to finish. If it has stopped, you can upgrade again {RUNNING_LOCK_EXPIRES_AFTER_MINUTES} minutes after its last status update."
    )
}

/// `UpdateCoolify::ensureNoUpgradeIsRunning`.
async fn ensure_no_upgrade_is_running(srv: &Srv) -> Result<(), UpdateError> {
    let status = srv
        .run_quiet(
            &[format!("cat {STATUS_FILE} 2>/dev/null || true")],
            "upgrade-status",
        )
        .await
        .unwrap_or_default();
    if is_running(&status, Utc::now()) {
        return Err(UpdateError::AlreadyRunning(already_running_message()));
    }
    Ok(())
}

/// `UpdateCoolify::handle`. `Ok(false)` when there is nothing to do.
pub async fn update_coolify(jobs: &Jobs, current: &str, manual: bool) -> Result<bool, String> {
    start_update(jobs, &UpdateConfig::from_env(), current, manual, None)
        .await
        .map_err(|e| e.message().to_owned())
}

/// `Upgrade::upgrade`: `UpdateCoolify::run(manual_update: true)`, and an error that stopped the
/// upgrade before the script started is written to the status file, so the upgrade modal of
/// every viewer shows it.
pub async fn upgrade_manually(jobs: &Jobs, current: &str) -> Result<bool, String> {
    upgrade_manually_with(jobs, &UpdateConfig::from_env(), current).await
}

/// [`upgrade_manually`] with the given settings.
pub async fn upgrade_manually_with(
    jobs: &Jobs,
    config: &UpdateConfig,
    current: &str,
) -> Result<bool, String> {
    match start_update(jobs, config, current, true, None).await {
        Ok(started) => Ok(started),
        Err(e) => {
            if let Err(status_error) = write_error(jobs, e.message()).await {
                tracing::warn!(error = %status_error, "could not write the upgrade error");
            }
            Err(e.message().to_owned())
        }
    }
}

/// `UpdateCoolifyJob::handle` after `CheckForUpdatesJob`: starts the automatic update to the
/// release the check resolved, and tells the root team when it could not start.
pub async fn run_update_job(jobs: &Jobs, config: &UpdateConfig, current: &str, resolved: Release) {
    match start_update(jobs, config, current, false, Some(resolved)).await {
        Ok(true) => tracing::info!(
            "Coolify upgrade script started. Result: {STATUS_FILE}, log: /data/coolify/source/upgrade-*.log."
        ),
        Ok(false) => {}
        // The running upgrade keeps its saved attempt, so its result is still reported.
        Err(UpdateError::AlreadyRunning(message)) => {
            tracing::warn!("Automatic update skipped: {message}");
        }
        Err(UpdateError::Failed(message)) => {
            tracing::error!("UpdateCoolifyJob failed: {message}");
            if let Err(status_error) = write_error(jobs, &message).await {
                tracing::warn!(error = %status_error, "could not write the upgrade error");
            }
            auto_update::failed(jobs, &message).await;
        }
    }
}

/// `UpdateCoolify::handle` with the reason an upgrade did not start. `resolved` is the release a
/// check just resolved, so an automatic update installs exactly what the check found.
pub async fn start_update(
    jobs: &Jobs,
    config: &UpdateConfig,
    current: &str,
    manual: bool,
    resolved: Option<Release>,
) -> Result<bool, UpdateError> {
    let Some(source) = &config.source else {
        return if manual {
            Err(no_source_message().into())
        } else {
            Ok(false)
        };
    };
    let settings = UpdateChannel::load(&jobs.0.db).await;
    // A custom image is installed when an admin upgrades to it, never on a schedule, with the
    // checked installation files of the running release.
    if settings.is_custom() {
        if !manual {
            return Ok(false);
        }
        let tag = settings
            .custom_tag
            .clone()
            .ok_or_else(|| "Enter the image tag to install in Settings > Updates.".to_owned())?;
        if !valid_custom_tag(&tag) {
            return Err(
                format!("{tag} is not an image tag, so the upgrade was not started.").into(),
            );
        }
        let assets = release::resolve_running(source, current).await?;
        release::verify_assets(&assets).await?;
        backup_database(jobs).await?;
        let srv = Srv::load(jobs, 0).await?;
        ensure_no_upgrade_is_running(&srv).await?;
        return Ok(run_upgrade(jobs, srv, config, &assets, &tag, Some("ghcr.io")).await?);
    }
    if !manual {
        // An image built or loaded on the server is replaced by its operator only.
        if !config.pull {
            return Ok(false);
        }
        let auto: bool = sqlx::query_scalar(
            "SELECT COALESCE(is_auto_update_enabled, false) FROM instance_settings WHERE id = 0",
        )
        .fetch_one(jobs.0.db.pool())
        .await
        .map_err(|e| e.to_string())?;
        if !auto {
            return Ok(false);
        }
    }
    let target = match resolved {
        Some(r) => r,
        None => {
            let r = release::resolve_stable(source).await?;
            release::save(&release::cache_path(), &r);
            r
        }
    };
    if !target.is_newer_than(current) {
        if !manual {
            return Ok(false);
        }
        let ordering =
            coolify_domain::semver::Version::parse(current).map(|c| target.version.precedence(&c));
        return Err(if ordering == Some(Ordering::Equal) {
            format!("Coolify {current} is the newest stable release.")
        } else {
            format!(
                "Cannot downgrade from {current} to {}. If you need to downgrade, please do so manually via Docker commands.",
                target.version
            )
        }
        .into());
    }
    release::verify_assets(&target).await?;
    backup_database(jobs).await?;
    // Check the lock before the attempt is saved, so a running upgrade keeps its own saved
    // attempt.
    let srv = Srv::load(jobs, 0).await?;
    ensure_no_upgrade_is_running(&srv).await?;
    let version = target.version.to_string();
    if !manual {
        auto_update::save_attempt(jobs, &version).await?;
    }
    let started = run_upgrade(jobs, srv, config, &target, &version, None).await?;
    if !manual {
        auto_update::started(jobs, current, &version);
    }
    Ok(started)
}

/// The commands that put the verified `upgrade.sh` of `assets` in place and run it: the
/// download is checked against the release's `SHA256SUMS` on the server, and `upgrade.sh` gets the
/// exact folder of the release and the checksum of its `SHA256SUMS`, so everything it downloads is
/// from that release and checked too.
pub fn upgrade_commands(
    assets: &Release,
    image_tag: &str,
    helper: &str,
    registry: &str,
) -> Result<(Vec<String>, Vec<String>), String> {
    let hash = assets.sums.get("upgrade.sh").ok_or_else(|| {
        format!(
            "The SHA256SUMS of release {} does not list upgrade.sh.",
            assets.tag()
        )
    })?;
    let check = format!(
        "echo {} | sha256sum -c --status",
        shell_arg(&format!("{hash}  {STAGED_SCRIPT}"))
    );
    let download = vec![
        format!(
            "curl -fsSL --proto '=https,http' --max-redirs 5 -o {STAGED_SCRIPT} {}",
            shell_arg(&format!("{}/upgrade.sh", assets.base))
        ),
        check.clone(),
    ];
    let run = vec![
        check,
        format!("mv -f {STAGED_SCRIPT} /data/coolify/source/upgrade.sh"),
        format!(
            "bash /data/coolify/source/upgrade.sh {} {} {} false {} {}",
            shell_arg(image_tag),
            shell_arg(helper),
            shell_arg(registry),
            shell_arg(&assets.base),
            shell_arg(&assets.sums_sha256),
        ),
    ];
    Ok((download, run))
}

/// `UpdateCoolify::update($registryUrl)`: runs the release's `upgrade.sh` for the version or
/// image tag. What can fail on the server before the upgrade starts (a missing local image, a
/// download that does not match) fails here, so it is reported and nothing was changed.
async fn run_upgrade(
    jobs: &Jobs,
    srv: Srv,
    config: &UpdateConfig,
    assets: &Release,
    image_tag: &str,
    registry_url: Option<&str>,
) -> Result<bool, String> {
    let db = jobs.0.db.pool();
    let (helper, registry): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT helper_version, docker_registry_url FROM instance_settings WHERE id = 0",
    )
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    let helper = helper_version(helper.as_deref());
    let registry = registry_url.map(str::to_owned).unwrap_or_else(|| {
        registry
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "docker.io".to_owned())
    });
    if !config.pull {
        let image = format!("{}:{image_tag}", config.image);
        let inspect = format!("docker image inspect {} >/dev/null", shell_arg(&image));
        if srv.run(&[inspect], "upgrade-image").await.is_err() {
            return Err(format!(
                "{image} is not on this server, and this installation does not pull images (COOLIFY_RS_PULL=false). Load the image on the server first, then upgrade."
            ));
        }
    }
    let (download, commands) = upgrade_commands(assets, image_tag, &helper, &registry)?;
    if let Err(e) = srv.run(&download, "upgrade-download").await {
        return Err(format!(
            "upgrade.sh of release {} could not be downloaded to the server, or it does not match its SHA256SUMS, so the upgrade was not started. {e}",
            assets.tag()
        ));
    }
    // `remote_process`: the script detaches before it stops this container.
    tokio::spawn(async move {
        if let Err(e) = srv.run(&commands, "upgrade").await {
            tracing::error!(error = %e, "the upgrade script failed");
        }
    });
    sqlx::query(
        "UPDATE instance_settings SET new_version_available = false, updated_at = $1 WHERE id = 0",
    )
    .bind(Utc::now().naive_utc())
    .execute(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(true)
}

type ScheduleRow = (Option<String>, Option<String>, bool, Option<String>);

/// `->cron($frequency)->timezone($instanceTimezone)`.
fn due_in_zone(frequency: &str, timezone: Option<&str>, now: DateTime<Utc>) -> bool {
    let Ok(cron) = crate::scheduler::parse_frequency(frequency) else {
        return false;
    };
    let zone = timezone.and_then(time_zone).unwrap_or(chrono_tz::UTC);
    cron.is_due(&in_zone(
        now.with_second(0)
            .unwrap_or(now)
            .with_nanosecond(0)
            .unwrap_or(now),
        zone,
    ))
}

/// The `UpdateCoolifyJob` line of `Kernel::scheduleUpdates`: runs in `coolify-rs boot` only, and
/// only with a release source. `CheckForUpdatesJob` is in [`crate::kernel`].
pub fn spawn_schedule(jobs: &Jobs, current: String) {
    let config = UpdateConfig::from_env();
    let Some(source) = config.source.clone() else {
        tracing::info!("no release source (COOLIFY_RS_CDN): update checks are off");
        return;
    };
    let jobs = jobs.clone();
    tokio::spawn(async move {
        loop {
            let now = Utc::now();
            let wait = 60 - now.second();
            tokio::time::sleep(Duration::from_secs(u64::from(wait))).await;
            let row: Result<ScheduleRow, _> = sqlx::query_as(
                "SELECT update_check_frequency, auto_update_frequency, COALESCE(is_auto_update_enabled, false), instance_timezone \
                 FROM instance_settings WHERE id = 0",
            )
            .fetch_one(jobs.0.db.pool())
            .await;
            let Ok((_check, auto, enabled, timezone)) = row else {
                continue;
            };
            let due = |frequency: &Option<String>| {
                frequency
                    .as_deref()
                    .is_some_and(|f| due_in_zone(f, timezone.as_deref(), Utc::now()))
            };
            // `UpdateCoolifyJob::handle`: `CheckForUpdatesJob` first, and the release it found.
            if enabled && due(&auto) {
                auto_update::check_result(&jobs, &current).await;
                match check_release(&jobs.0.db, &source, &current).await {
                    Ok(resolved) => run_update_job(&jobs, &config, &current, resolved).await,
                    Err(e) => tracing::warn!(error = %e, "the update check failed"),
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// Coolify's other channels, and anything unknown, are Stable; `previous_update_channel` is not read.
    #[test]
    fn only_custom_is_not_stable() {
        let row = |channel: Value, previous: Value| {
            let v = json!({"update_channel": channel, "previous_update_channel": previous, "update_custom_tag": "pr-1"});
            UpdateChannel::from_settings(v.as_object().unwrap_or(&serde_json::Map::new()))
        };
        for stored in [
            json!("stable"),
            json!("preview"),
            json!("nightly"),
            json!("beta"),
            json!(""),
            Value::Null,
        ] {
            let c = row(stored.clone(), json!("nightly"));
            assert_eq!(c.channel, "stable", "{stored}");
            assert!(!c.is_custom());
        }
        let c = row(json!("custom"), json!("nightly"));
        assert!(c.is_custom());
        assert_eq!(c.custom_tag.as_deref(), Some("pr-1"));
        assert_eq!(CHANNELS, ["stable", "custom"]);
    }

    #[test]
    fn a_custom_image_is_a_tag_and_nothing_else() {
        for tag in [
            "1.0.2",
            "pr-1234",
            "latest",
            "_x",
            "v1.2.3-rc.1",
            &"a".repeat(128),
        ] {
            assert!(valid_custom_tag(tag), "{tag}");
        }
        for tag in [
            "",
            "-x",
            ".x",
            "ghcr.io/evil/image:1",
            "evil/image",
            "image:tag",
            "https://example.com/upgrade.sh",
            "1.0;rm -rf /",
            "a b",
            "tag\n",
            &"a".repeat(129),
        ] {
            assert!(!valid_custom_tag(tag), "{tag}");
        }
    }

    /// The server downloads `upgrade.sh` from the exact release and checks it before it runs.
    #[test]
    fn the_upgrade_runs_the_checked_script_of_the_resolved_release() {
        let hash = "ab".repeat(32);
        let assets = Release {
            version: coolify_domain::semver::Version::parse("1.2.0")
                .unwrap_or_else(|| unreachable!()),
            base: "https://github.com/devsolux/coolify/releases/download/v1.2.0".to_owned(),
            sums: [("upgrade.sh".to_owned(), hash.clone())]
                .into_iter()
                .collect(),
            sums_sha256: "cd".repeat(32),
            versions: Value::Null,
            source: Source::github().label(),
        };
        let (download, run) =
            upgrade_commands(&assets, "1.2.0", "1.0.19", "docker.io").unwrap_or_default();
        assert_eq!(
            download,
            [
                "curl -fsSL --proto '=https,http' --max-redirs 5 -o /data/coolify/source/.upgrade.sh.download 'https://github.com/devsolux/coolify/releases/download/v1.2.0/upgrade.sh'".to_owned(),
                format!("echo '{hash}  /data/coolify/source/.upgrade.sh.download' | sha256sum -c --status"),
            ]
        );
        assert_eq!(run[0], download[1], "checked again right before it runs");
        assert_eq!(
            run[1],
            "mv -f /data/coolify/source/.upgrade.sh.download /data/coolify/source/upgrade.sh"
        );
        assert_eq!(
            run[2],
            format!(
                "bash /data/coolify/source/upgrade.sh '1.2.0' '1.0.19' 'docker.io' false 'https://github.com/devsolux/coolify/releases/download/v1.2.0' '{}'",
                "cd".repeat(32)
            )
        );
        assert!(download.iter().chain(&run).all(|c| !c.contains("latest")));
        let mut unlisted = assets.clone();
        unlisted.sums.clear();
        assert!(upgrade_commands(&unlisted, "1.2.0", "1.0.19", "docker.io").is_err());
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc.timestamp_opt(0, 0).unwrap())
    }

    /// coolify-rs releases are semantic versions; the update check compares them with the feed's
    /// latest version and the upgrade status with the target version.
    #[test]
    fn release_versions_compare() {
        assert_eq!(version_compare("1.0.1", "1.0.0"), Ordering::Greater);
        assert_eq!(version_compare("1.10.0", "1.9.3"), Ordering::Greater);
        assert_eq!(version_compare("2.0.0", "1.99.99"), Ordering::Greater);
        assert_eq!(version_compare("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(version_compare("1.0.0", "1.1.0"), Ordering::Less);
        let now = at("2026-11-01T10:10:00+00:00");
        let done = status_from_file("6|Done|2026-11-01T10:09:00+00:00", "1.0.1", "1.0.1", now);
        assert_ne!(done["status"], "in_progress");
        let waiting = status_from_file("6|Done|2026-11-01T10:09:00+00:00", "1.0.0", "1.0.1", now);
        assert_eq!(waiting["status"], "in_progress");
    }

    #[test]
    fn the_target_version_is_reached_when_the_running_version_is_not_older() {
        assert!(has_reached_target_version("1.0.1", "1.0.1"));
        assert!(has_reached_target_version("1.0.2", "1.0.1"));
        assert!(!has_reached_target_version("1.0.0", "1.0.1"));
        assert!(!has_reached_target_version("", "1.0.1"));
        assert!(!has_reached_target_version("1.0.1", ""));
        // An image tag that is not a version counts as reached.
        assert!(has_reached_target_version("1.0.1", "pr-1234"));
    }

    #[test]
    fn an_error_is_written_only_over_the_status_that_was_read() {
        let command =
            compare_and_write_command(" 2|Pulling images|2026-11-10T12:00:00+00:00\n", "error|x|y");
        assert_eq!(
            command,
            "sh -c 'if command -v flock >/dev/null 2>&1; then exec 9>\"$2\"; flock -w 10 9 || exit 1; fi; if [ \"$(cat \"$1\" 2>/dev/null)\" = \"$(printf %s \"$3\" | base64 -d)\" ]; then printf %s \"$4\" | base64 -d > \"$1\"; echo >> \"$1\"; fi' _ '/data/coolify/source/.upgrade-status' '/data/coolify/source/.upgrade-status.lock' 'MnxQdWxsaW5nIGltYWdlc3wyMDI2LTExLTEwVDEyOjAwOjAwKzAwOjAw' 'ZXJyb3J8eHx5'"
        );
        // No status file yet: the expected content is empty.
        assert!(compare_and_write_command("", "error|x|y").contains(" '' 'ZXJyb3J8eHx5'"));
    }

    #[test]
    fn the_error_line_has_no_separators_of_the_status_file() {
        assert_eq!(
            error_status_line(
                " The backup failed.\r\nError: a|b || c \n",
                at("2026-11-10T12:00:05Z")
            ),
            "error|The backup failed. Error: a b   c|2026-11-10T12:00:05+00:00"
        );
        // The line is a status that the upgrade modal shows.
        let status = status_from_file(
            &error_status_line("no space left", at("2026-11-10T12:00:05Z")),
            "1.0.0",
            "1.0.1",
            at("2026-11-10T12:01:00Z"),
        );
        assert_eq!(status["status"], "error");
        assert_eq!(status["message"], "no space left");
    }

    #[test]
    fn a_failed_backup_tells_the_reason_and_the_way_out() {
        assert_eq!(
            backup_failed_message(Some("pg_dump: connection refused")),
            "The database backup failed, so the update was not started. Error: pg_dump: connection refused You can turn off \"Backup before update\" in Settings > Backup to update without a backup."
        );
        assert_eq!(
            backup_failed_message(None),
            "The database backup failed, so the update was not started. You can turn off \"Backup before update\" in Settings > Backup to update without a backup."
        );
        assert_eq!(backup_failed_message(Some("")), backup_failed_message(None));
    }

    #[test]
    fn an_upgrade_that_is_already_running_is_not_a_failure() {
        let running = UpdateError::AlreadyRunning(already_running_message());
        assert!(
            running
                .message()
                .starts_with("Another Coolify upgrade is already running.")
        );
        assert!(running.message().contains("15 minutes"));
        assert_eq!(
            UpdateError::from("boom".to_owned()),
            UpdateError::Failed("boom".to_owned())
        );
    }

    #[test]
    fn running_lock() {
        let now = at("2026-11-01T10:10:00+00:00");
        assert!(is_running("3|Pulling|2026-11-01T10:00:00+00:00\n", now));
        assert!(!is_running("6|Done|2026-11-01T10:09:00+00:00", now));
        assert!(!is_running("error|Bad|2026-11-01T10:09:00+00:00", now));
        assert!(!is_running("3|Pulling|2026-11-01T09:00:00+00:00", now));
        assert!(!is_running("", now));
    }

    #[test]
    fn status_of_the_file() {
        let now = at("2026-11-01T10:10:00+00:00");
        let s = status_from_file("", "1.0.0", "1.0.1", now);
        assert_eq!(s["status"], "none");
        let s = status_from_file("3|Pulling|2026-11-01T10:09:00+00:00", "1.0.0", "1.0.1", now);
        assert_eq!(s["status"], "in_progress");
        assert_eq!(s["step"], 3);
        let s = status_from_file(
            "6|Upgrade complete|2026-11-01T10:09:00+00:00",
            "1.0.0",
            "1.0.1",
            now,
        );
        assert_eq!(
            s["status"], "in_progress",
            "the old version is still answering"
        );
        let s = status_from_file(
            "6|Upgrade complete|2026-11-01T10:09:00+00:00",
            "1.0.1",
            "1.0.1",
            now,
        );
        assert_eq!(s["status"], "complete");
        // A custom image tag is not a version: reached once the script is done.
        let s = status_from_file(
            "6|Upgrade complete|2026-11-01T10:09:00+00:00",
            "1.0.0",
            "pr-1234",
            now,
        );
        assert_eq!(s["status"], "complete");
        let s = status_from_file(
            "error|Failed|2026-11-01T10:09:00+00:00",
            "1.0.0",
            "1.0.1",
            now,
        );
        assert_eq!(s["status"], "error");
        let s = status_from_file("3|Pulling|2026-11-01T09:00:00+00:00", "1.0.0", "1.0.1", now);
        assert_eq!(s["status"], "none", "a stale file means nothing runs");
    }
}
