//! `routes/webhooks.php`, mounted under `/webhooks`, and what the handlers of
//! `Webhook\{Github,Gitlab,Gitea,Bitbucket}` share.

mod bitbucket;
mod gitea;
mod github;
mod gitlab;
mod payload;

use std::net::SocketAddr;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use coolify_db::applications::{self as apps, ApplicationRow};
use coolify_jobs::applications::queue::{QueueOptions, Queued};
use coolify_jobs::server::ServerInfo;
use serde_json::{Value, json};

use crate::state::AppState;
use crate::ui_sources as s;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/webhooks/source/github/redirect", get(s::github_redirect))
        .route("/webhooks/source/github/install", get(s::github_install))
        .route("/webhooks/source/gitlab/redirect", get(s::gitlab_redirect))
        .route("/webhooks/source/gitea/redirect", get(s::gitea_redirect))
        .route("/webhooks/source/github/events", post(github::normal))
        .route(
            "/webhooks/source/github/events/manual",
            post(github::manual),
        )
        .route("/webhooks/source/gitlab/events", post(gitlab::normal))
        .route(
            "/webhooks/source/gitlab/events/manual",
            post(gitlab::manual),
        )
        .route(
            "/webhooks/source/bitbucket/events/manual",
            post(bitbucket::manual),
        )
        .route("/webhooks/source/gitea/events", post(gitea::normal))
        .route("/webhooks/source/gitea/events/manual", post(gitea::manual))
        .route(
            "/webhooks/payments/stripe/events",
            post(crate::ui_subscription::stripe_events),
        )
}

/// `$request->server('REMOTE_ADDR')`.
fn client_address(peer: Option<&ConnectInfo<SocketAddr>>) -> String {
    peer.map_or_else(|| "127.0.0.1".to_owned(), |c| c.0.ip().to_string())
}

/// The `event_header` of `auditLogWebhookFailure()` (4.7.5 adds `X-Forgejo-Event`): the first
/// event header the request has.
pub(crate) fn event_header(headers: &HeaderMap) -> Option<String> {
    [
        "X-GitHub-Event",
        "X-Gitlab-Event",
        "X-Gitea-Event",
        "X-Forgejo-Event",
        "X-Event-Key",
    ]
    .iter()
    .find_map(|name| headers.get(*name)?.to_str().ok().map(str::to_owned))
}

/// `auditFailureDeduplicationWindow('webhook.{provider}.signature_failed', $context)` (4.7.5):
/// Sentinel pushes for a deleted server or an unpaid team fail until someone acts, so they are
/// recorded once an hour; other webhook failures once every 300 seconds.
pub(crate) fn failure_dedup_window(provider: &str, reason: &str) -> std::time::Duration {
    let seconds =
        if provider == "sentinel" && matches!(reason, "server_not_found" | "subscription_unpaid") {
            3600
        } else {
            300
        };
    std::time::Duration::from_secs(seconds)
}

/// `auditLogWebhookFailure($provider, $reason, $context)` with its audit row: `reason`,
/// `method`, `path` and `event_header`, then the context. `shouldRecordAuditEvent()` keeps the
/// first failure per source address, reason and server in each window.
pub(crate) async fn record_failure(
    state: &AppState,
    meta: &crate::audit::Meta,
    request: (&str, &str, &HeaderMap),
    provider: &str,
    reason: &str,
    context: serde_json::Map<String, Value>,
) {
    let (method, path, headers) = request;
    let event = format!("webhook.{provider}.signature_failed");
    let key = format!(
        "audit-failure-dedup:{event}:{}:{reason}:{}",
        meta.ip.as_deref().unwrap_or_default(),
        context
            .get("server_uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
    );
    if crate::rules::throttle(&key, 1, failure_dedup_window(provider, reason)).is_some() {
        return;
    }
    let team_id = context.get("team_id").and_then(Value::as_i64);
    let mut row = serde_json::Map::new();
    row.insert("reason".into(), json!(reason));
    row.insert("method".into(), json!(method));
    row.insert("path".into(), json!(path.trim_start_matches('/')));
    row.insert("event_header".into(), json!(event_header(headers)));
    row.extend(context);
    audit_failure(provider, reason, "");
    crate::audit::log_system(state, team_id, &event, Value::Object(row), "warning", meta).await;
}

/// `auditLogWebhookFailure($provider, $reason, $context)`.
pub(crate) fn audit_failure(provider: &str, reason: &str, detail: &str) {
    tracing::warn!(target: "audit", event = %format!("webhook.{provider}.signature_failed"), reason = %reason, detail = %detail, "webhook signature failed");
}

/// `handleError($e)` outside Livewire: the exception handler's answer.
fn server_error(message: &str) -> Response {
    tracing::error!(error = %message, "webhook failed");
    use axum::response::IntoResponse;
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(json!({"message": "Server Error"})),
    )
        .into_response()
}

/// The applications with the given ids, in the order given.
async fn load_apps(state: &AppState, ids: Vec<i64>) -> Result<Vec<ApplicationRow>, String> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(a) = apps::find_by_id(&state.db, id)
            .await
            .map_err(|e| e.to_string())?
        {
            out.push(a);
        }
    }
    Ok(out)
}

/// `Application::query()` with the source and branch filters of the handlers.
async fn application_ids(
    state: &AppState,
    source: Option<(i64, &str)>,
    project_id: Option<i64>,
    branch: Option<&str>,
) -> Result<Vec<i64>, String> {
    query_application_ids(state, source, project_id, branch, None).await
}

/// `manualWebhookApplications()`'s SQL prefilter: every repository form that
/// `manualWebhookRepositoryMatches()` accepts contains the repository name, so the database
/// discards unrelated applications that share the branch. The full match stays in Rust.
fn repository_pattern(full_name: &str) -> String {
    format!("%{}%", full_name.to_lowercase().replace('_', "\\_"))
}

async fn query_application_ids(
    state: &AppState,
    source: Option<(i64, &str)>,
    project_id: Option<i64>,
    branch: Option<&str>,
    repository: Option<&str>,
) -> Result<Vec<i64>, String> {
    let mut sql = String::from("SELECT id FROM applications WHERE deleted_at IS NULL");
    let mut n = 0;
    let mut next = || {
        n += 1;
        n
    };
    if source.is_some() {
        let (a, b) = (next(), next());
        sql.push_str(&format!(" AND source_id = ${a} AND source_type = ${b}"));
    }
    if project_id.is_some() {
        sql.push_str(&format!(" AND repository_project_id = ${}", next()));
    }
    if branch.is_some() {
        sql.push_str(&format!(" AND git_branch = ${}", next()));
    }
    if repository.is_some() {
        sql.push_str(&format!(
            " AND LOWER(git_repository) LIKE ${} ESCAPE '\\'",
            next()
        ));
    }
    let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.as_str()));
    if let Some((id, morph)) = source {
        q = q.bind(id).bind(morph);
    }
    if let Some(p) = project_id {
        q = q.bind(p as i32);
    }
    if let Some(b) = branch {
        q = q.bind(b);
    }
    if let Some(r) = repository {
        q = q.bind(repository_pattern(r));
    }
    q.fetch_all(state.db.pool())
        .await
        .map_err(|e| e.to_string())
}

/// `manualWebhookApplications($query, $fullName)`.
async fn manual_applications(
    state: &AppState,
    branch: Option<&str>,
    full_name: &str,
) -> Result<Vec<ApplicationRow>, String> {
    let ids = query_application_ids(state, None, None, branch, Some(full_name)).await?;
    Ok(load_apps(state, ids)
        .await?
        .into_iter()
        .filter(|a| payload::repository_matches(a.str("git_repository"), full_name))
        .collect())
}

/// `$application->destination->server->isFunctional()`.
async fn server_functional(state: &AppState, a: &ApplicationRow) -> bool {
    let Some(id) = a.server_id() else {
        return false;
    };
    match coolify_db::servers::find_by_id(&state.db, id).await {
        Ok(Some(row)) => ServerInfo::from_row(&row).is_functional(),
        _ => false,
    }
}

/// `$applications->groupBy(fn ($app) => $app->destination->server_id)`, flattened.
fn grouped_by_server(applications: Vec<ApplicationRow>) -> Vec<ApplicationRow> {
    let mut order: Vec<Option<i64>> = Vec::new();
    for a in &applications {
        let s = a.server_id();
        if !order.contains(&s) {
            order.push(s);
        }
    }
    let mut out = Vec::with_capacity(applications.len());
    for s in order {
        out.extend(applications.iter().filter(|a| a.server_id() == s).cloned());
    }
    out
}

/// A `webhook_secret` of a source (`GithubApp`, `GiteaApp`), which upstream casts `encrypted`:
/// `decryptString`, never `unserialize`, so the secret is the text it was saved as, also when it
/// reads like a serialized PHP string.
pub(crate) fn source_webhook_secret(
    enc: &coolify_compat::Encrypter,
    stored: &str,
) -> Option<String> {
    enc.decrypt_string(stored).ok()
}

/// A decrypted `manual_webhook_secret_*` column; the attribute cast leaves a plain value as is.
fn manual_secret(state: &AppState, a: &ApplicationRow, column: &str) -> Option<String> {
    let raw = a.str(column).filter(|s| !s.is_empty())?;
    let plain = state
        .encrypter
        .as_ref()
        .and_then(|e| {
            e.decrypt_string(raw)
                .or_else(|_| e.decrypt_maybe_serialized(raw))
                .ok()
        })
        .unwrap_or_else(|| raw.to_owned());
    (!plain.is_empty() && plain != "0").then_some(plain)
}

/// What `queue_application_deployment()` returned, as the handlers read it.
struct QueueResult {
    status: &'static str,
    message: &'static str,
    deployment_uuid: Option<String>,
}

/// `queue_application_deployment(application: ..., is_webhook: true, ...)`.
async fn queue_deployment(
    state: &AppState,
    a: &ApplicationRow,
    commit: Option<&str>,
    pull_request_id: i64,
    git_type: Option<&str>,
) -> Result<QueueResult, String> {
    let jobs = state
        .jobs
        .as_ref()
        .ok_or("Background jobs are not available.")?;
    let uuid = coolify_domain::new_public_id();
    let answer = jobs
        .queue_application_deployment(
            a,
            &uuid,
            QueueOptions {
                commit: Some(commit.unwrap_or("HEAD").to_owned()),
                is_webhook: true,
                pull_request_id,
                git_type: git_type.map(str::to_owned),
                ..Default::default()
            },
        )
        .await?;
    let message = answer.message();
    Ok(match answer {
        Queued::Queued { deployment_uuid } => QueueResult {
            status: "queued",
            message,
            deployment_uuid: Some(deployment_uuid),
        },
        Queued::Skipped { deployment_uuid } => QueueResult {
            status: "skipped",
            message,
            deployment_uuid: Some(deployment_uuid),
        },
        Queued::QueueFull => QueueResult {
            status: "queue_full",
            message,
            deployment_uuid: None,
        },
    })
}

/// `ApplicationPreview::create([...])` when the pull request has no preview yet, then
/// `($found ?? $pr_app)->recordSameRepository($sameRepository)` (4.7.7).
async fn ensure_preview(
    state: &AppState,
    a: &ApplicationRow,
    pull_request_id: i64,
    html_url: Option<&str>,
    git_type: &str,
    same_repository: bool,
) -> Result<(), String> {
    let jobs = state
        .jobs
        .as_ref()
        .ok_or("Background jobs are not available.")?;
    if jobs.find_preview(a.id, pull_request_id).await?.is_none() {
        jobs.create_preview(a, pull_request_id, html_url.unwrap_or_default(), git_type)
            .await?;
    }
    record_same_repository(state, a.id, pull_request_id, same_repository).await
}

/// `ApplicationPreview::recordSameRepository()` (4.7.7): whether the branch of the pull request is
/// in the repository of the application. Only then does the preview deploy the Compose file of
/// its pull request.
async fn record_same_repository(
    state: &AppState,
    application_id: i64,
    pull_request_id: i64,
    same_repository: bool,
) -> Result<(), String> {
    state.db.ensure_writable().map_err(|e| e.to_string())?;
    sqlx::query(
        "UPDATE application_previews SET is_same_repository = $3, updated_at = $4 \
         WHERE application_id = $1 AND pull_request_id = $2 AND deleted_at IS NULL \
           AND is_same_repository IS DISTINCT FROM $3",
    )
    .bind(application_id)
    .bind(i32::try_from(pull_request_id).unwrap_or(i32::MAX))
    .bind(same_repository)
    .bind(state.now())
    .execute(state.db.pool())
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// `ValidatesPreviewDeploymentRepository::isPreviewFromSameRepository()` (4.7.7): only a branch
/// in the repository itself deploys the Compose file of its pull request.
pub(crate) fn is_preview_from_same_repository(
    source: Option<&Value>,
    target: Option<&Value>,
) -> bool {
    // `is_scalar()` and `(string)`.
    let scalar = |v: Option<&Value>| match v {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(if *b { "1".to_owned() } else { String::new() }),
        _ => None,
    };
    let (Some(source), Some(target)) = (scalar(source), scalar(target)) else {
        return false;
    };
    let target = target.trim();
    !target.is_empty() && target == source.trim()
}

/// The audit line of a queued webhook deployment.
fn audit_queued(provider: &str, mode: &str, a: &ApplicationRow, deployment: Option<&str>) {
    tracing::info!(target: "audit", event = "webhook.deployment.queued", provider = %provider, mode = %mode, application_uuid = %a.uuid, deployment_uuid = %deployment.unwrap_or_default(), "webhook deployment queued");
}

fn name_of(a: &ApplicationRow) -> Value {
    json!(a.str("name"))
}

fn pr_public(a: &ApplicationRow) -> bool {
    a.setting_bool("is_pr_deployments_public_enabled")
}

/// `X-…` header helper used by the handlers.
fn header(headers: &HeaderMap, name: &str) -> String {
    payload::header_str(headers, name)
}

#[cfg(test)]
mod tests {
    use super::{
        event_header, failure_dedup_window, is_preview_from_same_repository, payload,
        repository_pattern, source_webhook_secret,
    };

    /// Upstream signs with the secret as saved: one that reads like a serialized PHP string is
    /// not unserialized, and one that does not decrypt is no secret.
    #[test]
    fn source_webhook_secrets_are_the_saved_text() {
        let enc =
            coolify_compat::Encrypter::new("base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
                .unwrap();
        for secret in [
            r#"s:3:"abc";"#,
            "plain-secret",
            r#"s:18446744073709551615:"x";"#,
        ] {
            assert_eq!(
                source_webhook_secret(&enc, &enc.encrypt_string(secret)).as_deref(),
                Some(secret)
            );
        }
        assert_eq!(source_webhook_secret(&enc, "not encrypted"), None);
    }

    /// `isPreviewFromSameRepository()` (v4.7.7): only equal, non-empty repository ids match.
    #[test]
    fn a_preview_is_from_the_same_repository_only_with_equal_ids() {
        use serde_json::{Value, json};
        let same = |a: Value, b: Value| is_preview_from_same_repository(Some(&a), Some(&b));
        assert!(same(json!(42), json!(42)));
        assert!(same(json!("{abc}"), json!(" {abc} ")));
        assert!(!same(json!(41), json!(42)));
        assert!(!same(json!(""), json!("")));
        assert!(!same(json!(null), json!(42)));
        assert!(!same(json!([1]), json!([1])));
        assert!(!is_preview_from_same_repository(None, Some(&json!(1))));
    }

    #[test]
    fn the_event_header_of_a_failure() {
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(event_header(&headers), None);
        headers.insert("x-forgejo-event", "push".parse().unwrap());
        assert_eq!(event_header(&headers).as_deref(), Some("push"));
        headers.insert("x-gitea-event", "pull_request".parse().unwrap());
        assert_eq!(event_header(&headers).as_deref(), Some("pull_request"));
        headers.insert("x-github-event", "ping".parse().unwrap());
        assert_eq!(event_header(&headers).as_deref(), Some("ping"));
    }

    /// `auditFailureDeduplicationWindow()`: one row an hour for a deleted server or an unpaid team.
    #[test]
    fn sentinel_failures_that_need_a_person_are_recorded_hourly() {
        assert_eq!(
            failure_dedup_window("sentinel", "server_not_found").as_secs(),
            3600
        );
        assert_eq!(
            failure_dedup_window("sentinel", "subscription_unpaid").as_secs(),
            3600
        );
        assert_eq!(
            failure_dedup_window("sentinel", "token_mismatch").as_secs(),
            300
        );
        assert_eq!(
            failure_dedup_window("github", "invalid_signature").as_secs(),
            300
        );
    }

    #[test]
    fn the_repository_prefilter_keeps_every_accepted_form() {
        assert_eq!(repository_pattern("Acme/My_Repo"), "%acme/my\\_repo%");
        // Every form `manualWebhookRepositoryMatches()` accepts contains the lowercase name.
        for url in [
            "https://github.com/Acme/My_Repo.git",
            "git@github.com:acme/my_repo.git",
            "acme/my_repo",
        ] {
            if payload::repository_matches(Some(url), "Acme/My_Repo") {
                assert!(url.to_lowercase().contains("acme/my_repo"), "{url}");
            }
        }
    }
}
