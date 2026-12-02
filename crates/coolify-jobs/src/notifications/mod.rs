//! Sending upstream's notifications: `app/Notifications`, the channels and the
//! `SendMessageTo*Job` / `SendWebhookJob` jobs. Port of what `$team->notify(new X(...))` does.
//!
//! # Interface
//!
//! ```ignore
//! // `$team->notify(new X(...))`: spawns delivery, never returns an error. Failures are logged
//! // and counted in `failure_count` as upstream does (auto-disable after 3 in a row).
//! notifications::notify(db, encrypter, team_id, Notification::Unreachable { server }).await;
//!
//! // The UI's send-test buttons (`new Test(channel: ...)`). Errors are returned for the page.
//! notifications::notify_test(db, encrypter, team_id, "discord", None).await?;
//! notifications::notify_test(db, encrypter, team_id, "email", Some(address)).await?;
//!
//! // Transactional mail through the instance settings (reset password, invitation, ...).
//! notifications::send_transactional(db, encrypter, "user@x.test", Mail::Test).await?;
//! ```
//!
//! [`Notification`] and [`Mail`] are built from plain data (names, uuids, urls), so callers need
//! no models. Upstream's queue is a tokio task per channel with the same tries and backoff (ADR
//! 0009: lost when the process restarts). [`deliver`] runs a notification to the end on the
//! current task (tests).

mod channels;
pub mod email_settings;
pub mod lookup;
mod markdown;
mod messages;
pub mod php;
pub mod plugin_events;
pub mod resource_stopped;
mod tracking;
mod views;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use coolify_compat::Encrypter;
use coolify_db::{Db, instance_settings};
use serde_json::Value;

pub use messages::{
    BackupTrigger, CommitDetails, DATABASE_BACKUP_THROTTLES, DOCKER_CLEANUP_FAILED_THROTTLE,
    DatabaseBackup, Deployment, DiscordMessage, FAILURE_REMINDER_INTERVAL_MINUTES,
    FAILURE_REMINDER_TEXT, FailureEvent, Mail, MailMessage, Notification, Preview, PushoverMessage,
    RestartKind, RestartLimit, ServerRef, SlackMessage, SslResource,
    TASK_AUTO_DISABLE_AFTER_FAILURES, TASK_AUTO_DISABLE_AFTER_HOURS, TASK_FAILED_THROTTLE, Task,
    TaskResource, TelegramMessage, TraefikServer, VOLUME_BACKUP_THROTTLES, VolumeBackup,
    blocked_titles, git_commit_link,
};

static VERSION: OnceLock<String> = OnceLock::new();

/// Sets `config('constants.coolify.version')` for the footers. Called by [`crate::Jobs::set_version`].
pub fn set_version(version: &str) {
    let _ = VERSION.set(version.to_owned());
}

/// The configuration the messages read.
#[derive(Debug, Clone, PartialEq)]
pub struct Ctx {
    /// `base_url()`.
    pub base_url: String,
    /// `config('app.url')`.
    pub app_url: String,
    /// `config('app.name')`.
    pub app_name: String,
    /// `config('constants.coolify.version')`.
    pub version: String,
    /// `isCloud()`.
    pub cloud: bool,
    /// `isDev()`.
    pub dev: bool,
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

impl Ctx {
    /// Reads `instance_settings` and the process environment (as `config/app.php`).
    pub async fn load(db: &Db) -> Self {
        let settings = instance_settings::row(db).await.unwrap_or_default();
        Self::from_settings(&settings)
    }

    fn from_settings(s: &coolify_db::records::Record) -> Self {
        let text = |k: &str| {
            s.get(k)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let app_url = env_or("APP_URL", "http://localhost");
        let port = env_or("APP_PORT", "8000");
        let dev = std::env::var("APP_ENV").is_ok_and(|v| v == "local");
        // `base_url()`.
        let base_url = if let Some(fqdn) = text("fqdn") {
            fqdn
        } else if let Some(ip) = text("public_ipv4") {
            if dev {
                format!("http://localhost:{port}")
            } else {
                format!("http://{ip}:{port}")
            }
        } else if let Some(ip) = text("public_ipv6") {
            format!("http://[{ip}]:{port}")
        } else {
            app_url.clone()
        };
        Self {
            base_url,
            app_url,
            app_name: env_or("APP_NAME", "Coolify"),
            version: VERSION
                .get()
                .cloned()
                .unwrap_or_else(|| coolify_domain::version::COOLIFY_VERSION.to_owned()),
            cloud: std::env::var("SELF_HOSTED").is_ok_and(|v| v == "false" || v == "0"),
            dev,
        }
    }
}

fn rate_limiter_state() -> &'static Mutex<Option<HashMap<String, Instant>>> {
    static SEEN: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
    &SEEN
}

/// `RateLimiter::attempt($key, 0, ..., $decay)`: true when the key is free, and marks it.
fn rate_limiter_attempt(key: &str, decay: Duration) -> bool {
    let mut guard = rate_limiter_state()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    map.retain(|_, until| *until > now);
    if map.contains_key(key) {
        return false;
    }
    map.insert(key.to_owned(), now + decay);
    true
}

/// `RateLimiter::tooManyAttempts($key, 0)`.
fn rate_limiter_taken(key: &str) -> bool {
    let guard = rate_limiter_state()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    guard
        .as_ref()
        .and_then(|m| m.get(key))
        .is_some_and(|until| *until > Instant::now())
}

/// `RateLimiter::hit($key, $decay)`.
fn rate_limiter_hit(key: &str, decay: Duration) {
    let mut guard = rate_limiter_state()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(key.to_owned(), Instant::now() + decay);
}

/// `NotificationThrottle::claim($notifiable, $notification, $sentBefore)`.
pub(crate) async fn claim_throttle(
    db: &Db,
    notifiable_type: &str,
    notifiable_id: i64,
    notification: &str,
    sent_before: Option<DateTime<Utc>>,
) -> Result<bool, sqlx::Error> {
    let pool = db.pool();
    if let Some(before) = sent_before {
        let renewed = sqlx::query(
            "UPDATE notification_throttles SET sent_at = now() WHERE notifiable_type = $1 \
             AND notifiable_id = $2 AND notification = $3 AND sent_at < $4",
        )
        .bind(notifiable_type)
        .bind(notifiable_id)
        .bind(notification)
        .bind(before)
        .execute(pool)
        .await?
        .rows_affected();
        if renewed == 1 {
            return Ok(true);
        }
    }
    let inserted = sqlx::query(
        "INSERT INTO notification_throttles (notifiable_type, notifiable_id, notification, sent_at) \
         VALUES ($1, $2, $3, now()) ON CONFLICT DO NOTHING",
    )
    .bind(notifiable_type)
    .bind(notifiable_id)
    .bind(notification)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(inserted == 1)
}

/// `NotificationThrottle::release`: true when a record was removed.
pub async fn release_throttle(
    db: &Db,
    notifiable_type: &str,
    notifiable_id: i64,
    notification: &str,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM notification_throttles WHERE notifiable_type = $1 AND notifiable_id = $2 AND notification = $3",
    )
    .bind(notifiable_type)
    .bind(notifiable_id)
    .bind(notification)
    .execute(db.pool())
    .await?
    .rows_affected()
        > 0)
}

/// `Server::sendReachableNotification`.
pub async fn send_reachable_notification(
    db: &Db,
    encrypter: Option<&Encrypter>,
    team_id: i64,
    server: ServerRef,
) {
    let released = release_throttle(db, SERVER_MODEL, server.id, UNREACHABLE_CLASS)
        .await
        .unwrap_or(false);
    if released {
        notify(db, encrypter, team_id, Notification::Reachable { server }).await;
    }
}

/// `Server::sendUnreachableNotification`: `NotificationThrottle::sendOnce(..., null, ...)`.
/// v4.7.9: a team without a channel for the event claims no throttle, so the first notification
/// after a channel is turned on is not swallowed.
pub async fn send_unreachable_notification(
    db: &Db,
    encrypter: Option<&Encrypter>,
    team_id: i64,
    server: ServerRef,
) {
    if !channels::any_enabled(db, encrypter, team_id, "server_unreachable").await {
        return;
    }
    let claimed = claim_throttle(db, SERVER_MODEL, server.id, UNREACHABLE_CLASS, None)
        .await
        .unwrap_or(false);
    if claimed {
        notify(db, encrypter, team_id, Notification::Unreachable { server }).await;
    }
}

const SERVER_MODEL: &str = "App\\Models\\Server";
const UNREACHABLE_CLASS: &str = "App\\Notifications\\Server\\Unreachable";
const HIGH_DISK_CLASS: &str = "App\\Notifications\\Server\\HighDiskUsage";

/// `NotificationThrottle::release($server, HighDiskUsage::class)`.
pub async fn release_high_disk_usage(db: &Db, server_id: i64) {
    if let Err(e) = release_throttle(db, SERVER_MODEL, server_id, HIGH_DISK_CLASS).await {
        tracing::warn!(error = %e, "could not release the disk usage throttle");
    }
}

/// `$team->getEnabledChannels('backup_failure') !== []`.
pub async fn backup_failure_channel_enabled(
    db: &Db,
    encrypter: Option<&Encrypter>,
    team_id: i64,
) -> bool {
    channels::any_enabled(db, encrypter, team_id, "backup_failure").await
}

/// `$notification->via($team) !== []`: whether any channel of the team would send it.
pub(crate) async fn has_channels(
    db: &Db,
    encrypter: Option<&Encrypter>,
    team_id: i64,
    notification: &Notification,
) -> bool {
    channels::has_channels(db, encrypter, team_id, notification).await
}

/// `$team->notify($notification)`. Runs the throttle and rate limit here, then delivers on a
/// spawned task for each channel. Never fails.
pub async fn notify(
    db: &Db,
    encrypter: Option<&Encrypter>,
    team_id: i64,
    notification: Notification,
) {
    let db = db.clone();
    let encrypter = encrypter.cloned();
    tokio::spawn(async move {
        deliver(&db, encrypter.as_ref(), team_id, notification).await;
    });
}

/// `notify` on the current task, waiting until every channel has finished.
pub async fn deliver(
    db: &Db,
    encrypter: Option<&Encrypter>,
    team_id: i64,
    notification: Notification,
) {
    plugin_events::emit(team_id, &notification);
    // 4.7.7: a notification without enabled channels is not sent and does not claim the throttle.
    if !channels::has_channels(db, encrypter, team_id, &notification).await {
        return;
    }
    if let Some(t) = notification.throttle() {
        let before = Utc::now() - chrono::Duration::minutes(t.minutes);
        match claim_throttle(
            db,
            &t.notifiable_type,
            t.notifiable_id,
            t.notification,
            Some(before),
        )
        .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                tracing::warn!(error = %e, "could not claim a notification throttle");
                return;
            }
        }
    }
    // `isEmailRateLimited`: `RateLimiter::attempt($key, 0, ..., 3600)`.
    if let Some(key) = notification.rate_limit_key()
        && !rate_limiter_attempt(&key, Duration::from_secs(3600))
    {
        return;
    }
    channels::deliver_all(db, encrypter, team_id, &notification).await;
}

/// `$team->notifyNow(new Test($emails, $channel))` and the Telegram page's direct send. Errors
/// are returned so the page can show them. Discord, Slack, Pushover and Webhook go through the
/// same request as the queued job, once; test notifications never count as delivery failures.
pub async fn notify_test(
    db: &Db,
    encrypter: Option<&Encrypter>,
    team_id: i64,
    channel: &str,
    emails: Option<String>,
) -> Result<(), String> {
    channels::send_test(db, encrypter, team_id, channel, emails).await
}

/// Transactional mail through the instance settings: `TransactionalEmailChannel`,
/// `send_user_an_email` and, for `Mail::Test`, `EmailChannel`.
pub async fn send_transactional(
    db: &Db,
    encrypter: Option<&Encrypter>,
    to: &str,
    mail: Mail,
) -> Result<(), String> {
    channels::send_transactional(db, encrypter, to, &mail).await
}

/// `send_user_an_email($mail, $email, asNotification: true)` and the instance test email with
/// "Send from the notification sender": mail through the instance settings that comes from the
/// notification sender when one is set.
pub async fn send_transactional_as_notification(
    db: &Db,
    encrypter: Option<&Encrypter>,
    to: &str,
    mail: Mail,
) -> Result<(), String> {
    channels::send_instance_mail(db, encrypter, to, &mail, true).await
}

/// Renders a notification on every channel, for the differential test.
pub fn render(
    ctx: &Ctx,
    notification: &Notification,
    commit_details: bool,
    timestamp: i64,
) -> Value {
    use coolify_compat::php_json::encode;
    let mail = notification.to_mail(ctx, commit_details);
    let slack = notification.to_slack(ctx);
    let telegram = notification.to_telegram(ctx);
    serde_json::json!({
        "subject": mail.as_ref().map(|m| m.subject.clone()),
        "html": mail.as_ref().map(|m| m.html.clone()),
        "discord_body": encode(&notification.to_discord(ctx).to_payload(ctx, timestamp)),
        "slack_body": encode(&channels::slack_body(ctx, "https://hooks.slack.com/services/x", &slack)),
        "mattermost_body": encode(&channels::slack_body(ctx, "https://mm.example/hooks/x", &slack)),
        "telegram_body": encode(&channels::telegram_payload(ctx, &telegram, " C ", Some("7"))),
        "pushover_body": encode(&notification.to_pushover(ctx).to_payload(ctx, "T", "U")),
        "webhook_body": encode(&notification.to_webhook(ctx)),
        "event": notification.event(),
    })
}

/// Renders a transactional mail, for the differential test.
pub fn render_mail(ctx: &Ctx, mail: &Mail) -> MailMessage {
    mail.render(ctx)
}

/// `$team->notify(new GeneralNotification($message, success: $success))`.
pub fn spawn_team_general(
    db: &coolify_db::Db,
    encrypter: Option<&coolify_compat::Encrypter>,
    team_id: i64,
    message: String,
    success: bool,
) {
    channels::spawn_general(db, encrypter, team_id, messages::general(message, success));
}
