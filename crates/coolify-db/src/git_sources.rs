//! What the deployment job reads and writes for git-based applications: the
//! source (`github_apps`), the deploy key, build-time variable order and the
//! commit columns of `application_deployment_queues`.

use chrono::NaiveDateTime;

use crate::records::{Record, parse_row};
use crate::{Db, DbError, DbResult};

/// A `github_apps` row (raw attributes).
pub async fn github_app(db: &Db, id: i64) -> DbResult<Option<Record>> {
    let row: Option<String> =
        sqlx::query_scalar("SELECT row_to_json(g)::text FROM github_apps g WHERE id = $1")
            .bind(id)
            .fetch_optional(db.pool())
            .await?;
    row.map(|t| parse_row(&t).map_err(|e| DbError::Schema(format!("decoding github app: {e}"))))
        .transpose()
}

/// `GithubApp::where('team_id', ...)->where('api_url', ...)->where('app_id', ...)
/// ->where('installation_id', ...)->first()` of `sourceForGithubInstallation()` (4.7.7): the
/// source of this installation, if one exists already.
pub async fn github_installation_source(
    db: &Db,
    team_id: i64,
    api_url: &str,
    app_id: i64,
    installation_id: i64,
) -> DbResult<Option<Record>> {
    let row: Option<String> = sqlx::query_scalar(
        "SELECT row_to_json(g)::text FROM github_apps g \
         WHERE team_id = $1 AND api_url = $2 AND app_id = $3::integer AND installation_id = $4::integer \
         ORDER BY id LIMIT 1",
    )
    .bind(team_id)
    .bind(api_url)
    .bind(app_id)
    .bind(installation_id)
    .fetch_optional(db.pool())
    .await?;
    row.map(|t| parse_row(&t).map_err(|e| DbError::Schema(format!("decoding github app: {e}"))))
        .transpose()
}

/// `$github_app->replicate(['uuid', 'installation_id', 'installation_account', 'deployments',
/// 'runner_group_id'])` and its `save()` with the new installation (4.7.7): a new source for an
/// installation on another account. Runner groups and approved permissions belong to one
/// installation. The id of the new row.
#[allow(clippy::too_many_arguments)]
pub async fn replicate_github_app(
    db: &Db,
    source_id: i64,
    uuid: &str,
    is_system_wide: bool,
    installation_id: i64,
    installation_account: Option<&str>,
    deployments: Option<&str>,
    now: NaiveDateTime,
) -> DbResult<i64> {
    use crate::servers::ColumnValue;
    db.ensure_writable()?;
    // A column left out of the copy keeps its default (NULL), so an empty value is dropped
    // rather than set: `replicate` binds only the values it writes.
    let mut drop = vec!["runner_group_id"];
    let mut set = vec![
        ("uuid", ColumnValue::Text(Some(uuid.to_owned()))),
        ("is_system_wide", ColumnValue::Bool(is_system_wide)),
        ("installation_id", ColumnValue::Int(installation_id)),
    ];
    for (column, value) in [
        ("installation_account", installation_account),
        ("deployments", deployments),
    ] {
        match value {
            Some(v) => set.push((column, ColumnValue::Text(Some(v.to_owned())))),
            None => drop.push(column),
        }
    }
    let mut tx = db.pool().begin().await?;
    let id = crate::application_ops::replicate(&mut tx, "github_apps", source_id, &drop, &set, now)
        .await?;
    tx.commit().await?;
    Ok(id)
}

/// The table of a Git source: `github_apps`, `gitlab_apps` or `gitea_apps`. Any other name is
/// refused, so a table name never reaches the SQL text unless it is one of these.
fn source_table(table: &str) -> DbResult<&'static str> {
    match table {
        "github_apps" => Ok("github_apps"),
        "gitlab_apps" => Ok("gitlab_apps"),
        "gitea_apps" => Ok("gitea_apps"),
        _ => Err(DbError::Schema("not a Git source table".into())),
    }
}

/// A row of `github_apps`, `gitlab_apps` or `gitea_apps` (raw attributes).
pub async fn source_row(db: &Db, table: &str, id: i64) -> DbResult<Option<Record>> {
    let table = source_table(table)?;
    let row: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT row_to_json(g)::text FROM {table} g WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(db.pool())
    .await?;
    row.map(|t| parse_row(&t).map_err(|e| DbError::Schema(format!("decoding git source: {e}"))))
        .transpose()
}

/// `$source->update([...])` after `refreshGitlabToken()` / `refreshGiteaToken()` or the OAuth
/// callback: the encrypted tokens and the expiry.
pub async fn store_oauth_tokens(
    db: &Db,
    table: &str,
    id: i64,
    access_token: &str,
    refresh_token: &str,
    expires_at: i64,
) -> DbResult<()> {
    db.ensure_writable()?;
    let table = source_table(table)?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {table} SET access_token = $1, refresh_token = $2, expires_at = $3, updated_at = NOW() AT TIME ZONE 'UTC' WHERE id = $4"
    )))
    .bind(access_token)
    .bind(refresh_token)
    .bind(expires_at as i32)
    .bind(id)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// `private_keys.private_key` (still encrypted) of a key id, any team.
pub async fn private_key_ciphertext(db: &Db, id: i64) -> DbResult<Option<String>> {
    let row: Option<Option<String>> =
        sqlx::query_scalar("SELECT private_key FROM private_keys WHERE id = $1")
            .bind(id)
            .fetch_optional(db.pool())
            .await?;
    Ok(row.flatten())
}

/// Ids of a resource's non-preview variables ordered by `key` (the database collation, as
/// `orderBy('key')` sorts them) or by `id`.
pub async fn variable_ids_ordered(
    db: &Db,
    resource_type: &str,
    resource_id: i64,
    by_key: bool,
) -> DbResult<Vec<i64>> {
    let sql = format!(
        "SELECT id FROM environment_variables WHERE resourceable_type = $1 AND resourceable_id = $2 AND is_preview = false ORDER BY {}",
        if by_key { "key" } else { "id" }
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(resource_type)
        .bind(resource_id)
        .fetch_all(db.pool())
        .await?)
}

/// `reuse_commit_message()`: the latest non-empty message of a deployment of this commit.
pub async fn latest_commit_message(
    db: &Db,
    application_id: i64,
    commit: &str,
) -> DbResult<Option<String>> {
    Ok(sqlx::query_scalar(
        // v4.7.9 (809fd6bb3): a skipped deployment has its reason as the message.
        "SELECT commit_message FROM application_deployment_queues WHERE application_id = $1 AND commit = $2 AND status != 'skipped' AND commit_message IS NOT NULL AND commit_message != '' ORDER BY id DESC LIMIT 1",
    )
    .bind(application_id.to_string())
    .bind(commit)
    .fetch_optional(db.pool())
    .await?)
}

/// `ApplicationDeploymentQueue::whereCommit($commit)->whereApplicationId($id)->update(['commit_message' => …])`.
pub async fn set_commit_message_for_commit(
    db: &Db,
    application_id: i64,
    commit: &str,
    message: &str,
    now: NaiveDateTime,
) -> DbResult<()> {
    db.ensure_writable()?;
    sqlx::query(
        "UPDATE application_deployment_queues SET commit_message = $1, updated_at = $2 WHERE commit = $3 AND application_id = $4 AND status != 'skipped'",
    )
    .bind(message)
    .bind(now)
    .bind(commit)
    .bind(application_id.to_string())
    .execute(db.pool())
    .await?;
    Ok(())
}

/// Which of `names` are deployment uuids (build helper containers).
pub async fn existing_deployment_uuids(db: &Db, names: &[String]) -> DbResult<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(
        "SELECT deployment_uuid FROM application_deployment_queues WHERE deployment_uuid = ANY($1)",
    )
    .bind(names)
    .fetch_all(db.pool())
    .await?)
}

/// `(team_id, private_key ciphertext)` of a private key.
pub async fn private_key_row(db: &Db, id: i64) -> DbResult<Option<(Option<i64>, String)>> {
    let row: Option<(Option<i64>, String)> =
        sqlx::query_as("SELECT team_id, private_key FROM private_keys WHERE id = $1")
            .bind(id)
            .fetch_optional(db.pool())
            .await?;
    Ok(row)
}

/// `in_progress` deployments run by `worker` (`horizon_job_worker`) → `failed`. Returns the IDs of
/// the rows it changed, so the caller can sync their status to GitHub.
pub async fn fail_in_progress_for_worker(
    db: &Db,
    worker: &str,
    now: NaiveDateTime,
) -> DbResult<Vec<i64>> {
    if worker.is_empty() || db.ensure_writable().is_err() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = sqlx::query_scalar(
        // v4.7.9 `Init`: `'finished_at' => Carbon::now()` with the status.
        "UPDATE application_deployment_queues SET status = 'failed', finished_at = $1, updated_at = $1 WHERE status = 'in_progress' AND horizon_job_worker = $2 RETURNING id",
    )
    .bind(now)
    .bind(worker)
    .fetch_all(db.pool())
    .await?;
    Ok(ids)
}
