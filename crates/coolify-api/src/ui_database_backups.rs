//! Session endpoints behind the backup pages of a database: `Project/Database/Backup/Index`,
//! `Project/Database/ScheduledBackups`, `Project/Database/CreateScheduledBackup`,
//! `Project/Database/Backup/Execution`, `Project\Database\BackupEdit`,
//! `Project\Database\BackupExecutions` and `Concerns/ManagesDatabaseBackup`, with the
//! `/download/backup/{executionId}` route of routes/web.php. v4.7.9: one Backups page, whose
//! schedules open in a modal and whose `Backup\ExecutionHistory` lists the executions of every
//! schedule.

use axum::Extension;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use coolify_db::database_pages as pages;
use coolify_db::database_parts::{self as parts, NewBackup};
use coolify_db::databases::{self as dbs, DatabaseRow, Kind};
use coolify_db::records::Record;
use coolify_db::servers::ColumnValue;
use coolify_db::volume_backups as vb;
use coolify_jobs::databases::s3::S3Target;
use futures_util::stream;
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt as _;

use crate::audit::Meta;
use crate::auth::AuthCtx;
use crate::response::{ApiError, ApiResult, PhpJson, ok};
use crate::state::AppState;
use crate::ui_database_general::{server_of, toasts};

const NOT_FOUND: ApiError = ApiError::Message(StatusCode::NOT_FOUND, "Database not found.");

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/ui/databases/{uuid}/backups", get(index).post(create))
        .route("/ui/databases/{uuid}/backups/{backup}", get(edit))
        .route("/ui/databases/{uuid}/backups/{backup}/action", post(action))
        .route(
            "/ui/databases/{uuid}/backups/{backup}/delete",
            post(destroy),
        )
        .route("/ui/databases/{uuid}/backup-executions", get(history))
        .route(
            "/ui/databases/{uuid}/backup-executions/cleanup-failed",
            post(history_cleanup_failed),
        )
        .route(
            "/ui/databases/{uuid}/backup-executions/cleanup-deleted",
            post(history_cleanup_deleted),
        )
        .route(
            "/ui/databases/{uuid}/backup-executions/{execution}/delete",
            post(history_delete),
        )
        .route("/ui/backup-downloads", post(prepare_download))
        .route("/ui/backup-downloads/{id}", get(check_download))
        .route("/download/backup/{execution}", get(download))
        .route("/download/volume-backup/{execution}", get(download_volume))
        .route_layer(from_fn_with_state(state, crate::session::ui_guard))
}

/// `isBackupSolutionAvailable()`.
fn backup_available(kind: Kind) -> bool {
    !matches!(kind, Kind::Redis | Kind::Keydb | Kind::Dragonfly)
}

async fn find(state: &AppState, ctx: &AuthCtx, uuid: &str) -> Result<DatabaseRow, ApiError> {
    dbs::find_with_service(&state.db, ctx.team_id, uuid)
        .await?
        .ok_or(NOT_FOUND)
}

async fn find_backup(
    state: &AppState,
    ctx: &AuthCtx,
    d: &DatabaseRow,
    backup: &str,
) -> Result<Record, ApiError> {
    parts::backup_of(&state.db, ctx.team_id, d.morph(), d.id, backup)
        .await?
        .ok_or(ApiError::Message(StatusCode::NOT_FOUND, "Not found."))
}

/// `$backup->s3Storages` (or `s3`) names, joined.
async fn storage_names(state: &AppState, backup: &Record) -> Result<String, ApiError> {
    let id = parts::id_of(backup);
    let rows = parts::backup_destinations(&state.db, id).await?;
    let mut names: Vec<String> = rows
        .iter()
        .filter_map(|r| parts::str_of(r, "name").map(str::to_owned))
        .collect();
    if names.is_empty()
        && let Some(primary) = backup.get("s3_storage_id").and_then(Value::as_i64)
        && let Some(row) = parts::s3_by_id(&state.db, primary).await?
        && let Some(name) = parts::str_of(&row, "name")
    {
        names.push(name.to_owned());
    }
    Ok(names.join(", "))
}

/// `Backup\Index` and `ScheduledBackups`.
async fn index(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    if !backup_available(d.kind) {
        return Ok(ok(json!({"unavailable": true})).into_response());
    }
    let rows = pages::scheduled_backups(&state.db, d.morph(), d.id).await?;
    let mut schedules = Vec::with_capacity(rows.len());
    for row in &rows {
        let latest = parts::latest_execution(&state.db, parts::id_of(row)).await?;
        schedules.push(json!({
            "id": row.get("id"),
            "uuid": row.get("uuid"),
            "frequency": row.get("frequency"),
            "enabled": row.get("enabled"),
            "save_s3": row.get("save_s3"),
            "s3_names": storage_names(&state, row).await?,
            // v4.7.9: the storages with their bucket or type, for the S3 badge and its tooltip.
            "s3": crate::ui_volume_backups::s3_rows(&state, row, "scheduled_database_backup_s3_storage", "scheduled_database_backup_id").await?,
            "latest_status": latest.as_ref().and_then(|l| l.get("status")),
            "latest_finished_at": latest.as_ref().and_then(|l| l.get("finished_at")),
            "executions_count": row.get("executions_count"),
        }));
    }
    Ok(ok(json!({
        "schedules": schedules,
        "team_id": d.team_id,
        // `can('manageBackups', $database)`.
        "can_manage": ctx.is_team_admin(),
    }))
    .into_response())
}

/// `CreateScheduledBackup::submit`.
async fn create(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: Meta,
    Path(uuid): Path<String>,
    body: Bytes,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    if !ctx.is_team_admin() {
        return Err(ApiError::Unauthorized);
    }
    if !backup_available(d.kind) {
        return Ok(ok(toasts(&[(
            "error",
            "Scheduled backups are not supported for this database type.",
        )]))
        .into_response());
    }
    let input: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let frequency = input
        .get("frequency")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if frequency.trim().is_empty() {
        let mut errors = Map::new();
        errors.insert(
            "frequency".into(),
            json!(["The frequency field is required."]),
        );
        return Err(ApiError::Validation(errors));
    }
    if !coolify_compat::cron::validate_cron_expression(frequency) {
        return Ok(ok(toasts(&[("error", "Invalid Cron / Human expression.")])).into_response());
    }
    let mut fields: Vec<(&'static str, ColumnValue)> = vec![
        ("enabled", ColumnValue::Bool(true)),
        ("frequency", ColumnValue::Text(Some(frequency.to_owned()))),
        ("save_s3", ColumnValue::Bool(false)),
    ];
    let default_db = match d.kind {
        Kind::Postgresql => Some("postgres_db"),
        Kind::Mysql => Some("mysql_database"),
        Kind::Mariadb => Some("mariadb_database"),
        Kind::Clickhouse => Some("clickhouse_db"),
        _ => None,
    };
    if let Some(column) = default_db {
        fields.push((
            "databases_to_backup",
            ColumnValue::Text(d.str(column).map(str::to_owned)),
        ));
    }
    // Odoo keeps its data in databases that the user creates in Odoo, so the database that the
    // container env names (POSTGRES_DB=postgres) stays empty.
    if d.is_service() {
        let service_type: Option<Option<String>> = sqlx::query_scalar(
            "SELECT s.service_type FROM services s JOIN service_databases sd ON sd.service_id = s.id WHERE sd.id = $1",
        )
        .bind(d.id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(|_| ApiError::Internal)?;
        if service_type.flatten().as_deref() == Some("odoo") {
            fields.push(("dump_all", ColumnValue::Bool(true)));
        }
    }
    let (_, backup_uuid) = parts::create_backup(
        &state.db,
        &NewBackup {
            team_id: d.team_id,
            morph: d.morph(),
            database_id: d.id,
            fields,
            numeric_fields: vec![],
        },
        state.now(),
    )
    .await?;
    crate::audit::log(
        &state,
        &ctx,
        &meta,
        "ui.database.backup_schedule_created",
        json!({
            "team_id": d.team_id,
            "database_uuid": d.uuid,
            "database_name": d.str("name"),
            "backup_uuid": backup_uuid,
            "frequency": frequency,
            "save_s3": false,
        }),
        "info",
    )
    .await;
    Ok(ok(json!({"backup_uuid": backup_uuid})).into_response())
}

/// `BackupEdit::syncData()`: the form as the record holds it, with its S3 options.
async fn edit(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, backup)): Path<(String, String)>,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    let b = find_backup(&state, &ctx, &d, &backup).await?;
    Ok(ok(edit_payload(&state, &d, &b).await?).into_response())
}

async fn edit_payload(state: &AppState, d: &DatabaseRow, b: &Record) -> Result<Value, ApiError> {
    const FIELDS: &[&str] = &[
        "enabled",
        "frequency",
        "database_backup_retention_amount_locally",
        "database_backup_retention_days_locally",
        "database_backup_retention_max_storage_locally",
        "database_backup_retention_amount_s3",
        "database_backup_retention_days_s3",
        "database_backup_retention_max_storage_s3",
        "save_s3",
        "disable_local_backup",
        "databases_to_backup",
        "dump_all",
        "timeout",
        "missing_backup_notification_days",
    ];
    let id = parts::id_of(b);
    let selected = crate::ui_settings::selected_storages(state, id).await?;
    let available = crate::ui_settings::available_storages(state, d.team_id, &selected).await?;
    let mut form = Map::new();
    for k in FIELDS {
        form.insert((*k).to_owned(), b.get(*k).cloned().unwrap_or(Value::Null));
    }
    let ids: Vec<i64> = if selected.is_empty() {
        available.iter().take(1).map(|s| s.0).collect()
    } else {
        selected
    };
    form.insert("s3_storage_ids".into(), json!(ids));
    let timezone = server_of(state, d)
        .await?
        .and_then(|s| {
            s.settings
                .get("server_timezone")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Instance timezone".to_owned());
    // `$isServiceSqlDatabase`: a service database picks its databases like a standalone one.
    let is_service_sql_database = b.get("database_type").and_then(Value::as_str)
        == Some(r"App\Models\ServiceDatabase")
        && matches!(d.kind, Kind::Postgresql | Kind::Mysql | Kind::Mariadb);
    Ok(json!({
        "uuid": b.get("uuid"),
        "database_type": b.get("database_type"),
        "is_service_sql_database": is_service_sql_database,
        "form": form,
        "timezone": timezone,
        "storages": available.iter().map(|(id, name, usable)| json!({"id": id, "name": name, "is_usable": usable})).collect::<Vec<_>>(),
    }))
}

/// `BackupEdit::submit`, `toggleS3`, `toggleEnabled` and `backupNow`, with the trait
/// `Concerns/ManagesDatabaseBackup` (`toggleDatabaseBackup`, `queueDatabaseBackup`).
async fn action(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: Meta,
    Path((uuid, backup)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    if !ctx.is_team_admin() {
        return Err(ApiError::Unauthorized);
    }
    let b = find_backup(&state, &ctx, &d, &backup).await?;
    let id = parts::id_of(&b);
    let input: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut form = input
        .get("form")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let name = d.str("name").unwrap_or_default().to_owned();
    match input
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "toggleEnabled" => {
            let on = b.get("enabled") != Some(&json!(true));
            parts::update_backup(
                &state.db,
                id,
                &[("enabled", ColumnValue::Bool(on))],
                &[],
                state.now(),
            )
            .await?;
            crate::audit::log(
                &state,
                &ctx,
                &meta,
                "ui.database.backup_schedule_updated",
                json!({
                    "team_id": d.team_id,
                    "database_uuid": d.uuid,
                    "database_name": name,
                    "backup_uuid": b.get("uuid"),
                    "changed_fields": ["enabled"],
                }),
                "info",
            )
            .await;
            let mut res = toasts(&[(
                "success",
                if on {
                    "Backup enabled."
                } else {
                    "Backup disabled."
                },
            )]);
            let fresh = find_backup(&state, &ctx, &d, &backup).await?;
            res["backup"] = edit_payload(&state, &d, &fresh).await?;
            Ok(ok(res).into_response())
        }
        kind @ ("submit" | "toggleS3") => {
            if kind == "toggleS3" {
                let flag = |k: &str| form.get(k).and_then(Value::as_bool).unwrap_or(false);
                let on = flag("save_s3");
                let selected = crate::ui_settings::selected_storages(&state, id).await?;
                let available =
                    crate::ui_settings::available_storages(&state, d.team_id, &selected).await?;
                let picked = form
                    .get("s3_storage_ids")
                    .and_then(Value::as_array)
                    .is_some_and(|a| {
                        a.iter().any(|x| {
                            x.as_i64()
                                .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
                                .is_some_and(|n| available.iter().any(|s| s.0 == n))
                        })
                    });
                if !on && !picked {
                    return Ok(ok(toasts(&[(
                        "error",
                        "Select a usable S3 storage before enabling S3 backups.",
                    )]))
                    .into_response());
                }
                let keep = !on && flag("disable_local_backup");
                form.insert("save_s3".into(), json!(!on));
                form.insert("disable_local_backup".into(), json!(keep));
            }
            // `BackupEdit::submit`: a storage that is not a destination of the schedule yet
            // (`newS3StorageIds()`) needs write access on the whole team of the schedule.
            let mut current = crate::ui_settings::selected_storages(&state, id).await?;
            current.extend(b.get("s3_storage_id").and_then(Value::as_i64));
            let adds_storage = form
                .get("save_s3")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && form
                    .get("s3_storage_ids")
                    .and_then(Value::as_array)
                    .is_some_and(|ids| {
                        ids.iter().any(|x| {
                            x.as_i64()
                                .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
                                .is_some_and(|n| n != 0 && !current.contains(&n))
                        })
                    });
            if adds_storage && !ctx.can_use_team_credentials() {
                let mut res = toasts(&[(
                    "error",
                    "You need write access on the whole team to add an S3 storage to this backup.",
                )]);
                res["backup"] = edit_payload(&state, &d, &b).await?;
                return Ok(ok(res).into_response());
            }
            match crate::ui_settings::save_backup(
                &state,
                &ctx,
                &meta,
                &b,
                &form,
                d.team_id,
                Some((&d.uuid, &name)),
            )
            .await?
            {
                Ok(()) => {
                    let mut res = toasts(&[("success", "Backup updated successfully.")]);
                    let fresh = find_backup(&state, &ctx, &d, &backup).await?;
                    res["backup"] = edit_payload(&state, &d, &fresh).await?;
                    Ok(ok(res).into_response())
                }
                Err(message) => {
                    let mut res = toasts(&[("error", &message)]);
                    let fresh = find_backup(&state, &ctx, &d, &backup).await?;
                    res["backup"] = edit_payload(&state, &d, &fresh).await?;
                    Ok(ok(res).into_response())
                }
            }
        }
        "backupNow" => {
            if !d.str("status").unwrap_or_default().starts_with("running") {
                return Ok(ok(toasts(&[(
                    "error",
                    "The database must be running to start a backup.",
                )]))
                .into_response());
            }
            let jobs = state.jobs.as_ref().ok_or(ApiError::NotPorted)?;
            jobs.spawn_database_backup(id);
            crate::audit::log(
                &state,
                &ctx,
                &meta,
                "ui.database.backup_started",
                json!({
                    "team_id": d.team_id,
                    "database_uuid": d.uuid,
                    "database_name": name,
                    "backup_uuid": b.get("uuid"),
                }),
                "info",
            )
            .await;
            // v4.7.9: a standalone database shows its executions on the same page. A service
            // database goes to the executions of the schedule, where the `success` event is lost.
            if d.is_service() {
                return Ok(ok(json!({"redirect_executions": true})).into_response());
            }
            Ok(ok(toasts(&[(
                "success",
                "Backup queued. It will be available in a few minutes.",
            )]))
            .into_response())
        }
        _ => Err(ApiError::Message(StatusCode::NOT_FOUND, "Not found.")),
    }
}

async fn confirmed(state: &AppState, ctx: &AuthCtx, input: &Value) -> Result<bool, ApiError> {
    crate::ui::password_confirmed(
        state,
        ctx.user_id,
        input.get("password").and_then(Value::as_str),
    )
    .await
}

const BAD_PASSWORD: ApiError = ApiError::Message(
    StatusCode::UNPROCESSABLE_ENTITY,
    "The provided password is incorrect.",
);

fn selected(input: &Value, key: &str) -> bool {
    input
        .get("selected")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(key)))
}

/// `BackupEdit::delete`.
async fn destroy(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: Meta,
    Path((uuid, backup)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    if !ctx.is_team_admin() {
        return Err(ApiError::Unauthorized);
    }
    let input: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !confirmed(&state, &ctx, &input).await? {
        return Err(BAD_PASSWORD);
    }
    let b = find_backup(&state, &ctx, &d, &backup).await?;
    let jobs = state.jobs.as_ref().ok_or(ApiError::NotPorted)?;
    // v4.7.9: `DeleteScheduledDatabaseBackup::run($this->backup, $server, ...)`.
    let server = server_of(&state, &d).await?;
    if let Err(message) = jobs
        .delete_scheduled_database_backup(
            &b,
            server.as_ref(),
            selected(&input, "delete_associated_backups_locally"),
            selected(&input, "delete_associated_backups_s3"),
        )
        .await
    {
        return Ok(ok(toasts(&[(
            "error",
            &format!("Failed to delete backup: {message}"),
        )]))
        .into_response());
    }
    crate::audit::log(
        &state,
        &ctx,
        &meta,
        "ui.database.backup_schedule_deleted",
        json!({
            "team_id": d.team_id,
            "database_uuid": d.uuid,
            "database_name": d.str("name"),
            "backup_uuid": b.get("uuid"),
        }),
        "info",
    )
    .await;
    Ok(ok(json!({"deleted": true})).into_response())
}

/// `redactBackupExecutionMessage`, for the admins that open this page.
async fn secrets(state: &AppState, d: &DatabaseRow) -> Vec<String> {
    let Ok(c) = crate::routes::databases::credentials(state, d).await else {
        return vec![];
    };
    let mut out: Vec<String> = d
        .kind
        .encrypted_columns()
        .iter()
        .map(|column| c.secret(column))
        .filter(|s| !s.is_empty())
        .collect();
    out.extend(
        c.variables
            .iter()
            .filter(|v| v.is_shown_once)
            .filter_map(|v| v.resolved.clone())
            .filter(|v| !v.is_empty()),
    );
    out
}

/// The ids of the backup schedules of a database (`$database->scheduledBackups()->select('id')`).
async fn schedule_ids(state: &AppState, d: &DatabaseRow) -> Result<Vec<i64>, ApiError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM scheduled_database_backups WHERE database_type = $1 AND database_id = $2",
    )
    .bind(d.morph())
    .bind(d.id)
    .fetch_all(state.db.pool())
    .await
    .map_err(coolify_db::DbError::from)?)
}

/// `ExecutionHistory::SORT_COLUMNS` with the direction of a `sortBy` value such as `size_desc`.
fn history_sort(sort_by: &str) -> Option<(&'static str, &'static str)> {
    let (column, direction) = sort_by.split_once('_')?;
    let column = match column {
        "schedule" => "schedule",
        "status" => "status",
        "started" => "started",
        "size" => "size",
        _ => return None,
    };
    let direction = match direction {
        "asc" => "ASC",
        "desc" => "DESC",
        _ => return None,
    };
    Some((column, direction))
}

/// The `ORDER BY` of `ExecutionHistory::executionQuery()`.
fn history_order(column: &str, direction: &str) -> String {
    let first = match column {
        "schedule" => format!(
            "(SELECT b.frequency FROM scheduled_database_backups b WHERE b.id = e.scheduled_database_backup_id) {direction}, "
        ),
        "status" => format!("e.status {direction}, "),
        "size" => format!("CAST(NULLIF(e.size::text, '') AS BIGINT) {direction}, "),
        _ => String::new(),
    };
    let created = if column == "started" {
        direction
    } else {
        "DESC"
    };
    format!("{first}e.created_at {created}, e.id DESC")
}

/// v4.7.9 `Backup\ExecutionHistory::render()`: the executions of every backup schedule of the
/// database, one page, sorted on the server.
async fn history(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    let db = &state.db;
    // `updatedPerPage()`: 1 to 100.
    let per_page = q
        .get("per_page")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(10)
        .clamp(1, 100);
    let mut page = q
        .get("page")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let sort_by = q
        .get("sort")
        .filter(|s| history_sort(s).is_some())
        .map_or("started_desc", String::as_str);
    let (column, direction) = history_sort(sort_by).unwrap_or(("started", "DESC"));
    let ids = schedule_ids(&state, &d).await?;
    let schedules = pages::scheduled_backups(db, d.morph(), d.id).await?;
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM scheduled_database_backup_executions WHERE scheduled_database_backup_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_one(db.pool())
    .await
    .map_err(coolify_db::DbError::from)?;
    // A page after the last one shows the last page.
    let last_page = ((total + per_page - 1) / per_page).max(1);
    page = page.min(last_page);
    let texts: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT row_to_json(e)::text FROM scheduled_database_backup_executions e WHERE e.scheduled_database_backup_id = ANY($1) ORDER BY {} LIMIT $2 OFFSET $3",
        history_order(column, direction)
    )))
    .bind(&ids)
    .bind(per_page)
    .bind((page - 1) * per_page)
    .fetch_all(db.pool())
    .await
    .map_err(coolify_db::DbError::from)?;
    let secrets = secrets(&state, &d).await;
    let locked: Vec<&str> = secrets.iter().map(String::as_str).collect();
    let mut list = Vec::with_capacity(texts.len());
    for text in texts {
        let Ok(row) = serde_json::from_str::<Record>(&text) else {
            continue;
        };
        list.push(history_row(&state, &d, &schedules, &row, &locked).await?);
    }
    let timezone = server_of(&state, &d).await?.and_then(|s| {
        s.settings
            .get("server_timezone")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    Ok(ok(json!({
        "executions": list,
        "total": total,
        "page": page,
        "per_page": per_page,
        "last_page": last_page,
        "sort": sort_by,
        "server_timezone": timezone,
        "s3_downloads": s3_downloads_enabled(&state).await,
        "can_delete": ctx.is_team_admin(),
        "can_manage": ctx.is_team_admin(),
    }))
    .into_response())
}

/// `ExecutionHistory::formatExecution()`.
async fn history_row(
    state: &AppState,
    d: &DatabaseRow,
    schedules: &[Record],
    row: &Record,
    locked: &[&str],
) -> Result<Value, ApiError> {
    let id = parts::id_of(row);
    let schedule_id = row
        .get("scheduled_database_backup_id")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let schedule = schedules
        .iter()
        .find(|s| parts::id_of(s) == schedule_id)
        .and_then(|s| parts::str_of(s, "frequency"))
        .unwrap_or_default();
    // `$execution->s3Replicas` with their storages: a storage of another team is "Unavailable".
    // The storage as `ReplicaRow` (name, bucket, team, type), then `s3_uploaded` and
    // `s3_storage_deleted` of the replica.
    type Replica = (
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<bool>,
        Option<bool>,
    );
    let replicas: Vec<Replica> =
        sqlx::query_as(
            "SELECT s.name::text, s.bucket::text, s.team_id, s.type::text, r.s3_uploaded, r.s3_storage_deleted FROM database_backup_s3_replicas r LEFT JOIN s3_storages s ON s.id = r.s3_storage_id WHERE r.execution_id = $1 ORDER BY r.id",
        )
        .bind(id)
        .fetch_all(state.db.pool())
        .await
        .map_err(coolify_db::DbError::from)?;
    let labels: Vec<crate::ui_volume_backups::ReplicaRow> = replicas
        .iter()
        .map(|(name, bucket, team, kind, _, _)| (name.clone(), bucket.clone(), *team, kind.clone()))
        .collect();
    let s3_storages = crate::ui_volume_backups::replica_storages_text(&labels, d.team_id);
    let s3_names: Vec<String> = replicas
        .iter()
        .map(|(name, _, team, _, _, _)| {
            if *team == Some(d.team_id) {
                name.clone().unwrap_or_default()
            } else {
                "Unavailable".to_owned()
            }
        })
        .collect();
    let has_live_s3_copies = replicas
        .iter()
        .any(|(_, _, _, _, uploaded, deleted)| *uploaded == Some(true) && *deleted != Some(true));
    let status = parts::str_of(row, "status").unwrap_or_default().to_owned();
    // `isDownloadable()`
    let downloadable = status == "success"
        && (!parts::bool_of(row, "local_storage_deleted")
            || parts::bool_of(row, "s3_uploaded") && !parts::bool_of(row, "s3_storage_deleted"));
    let message =
        parts::str_of(row, "message").map(|m| coolify_compat::redact::redact_text(m, &[], locked));
    Ok(json!({
        "id": id,
        "uuid": row.get("uuid"),
        "schedule": schedule,
        "s3_names": s3_names,
        "s3_tooltip": (!s3_storages.is_empty()).then(|| format!("S3 storage: {s3_storages}")),
        "status": status,
        "started_at": row.get("created_at"),
        // `$execution->finished_at ?? $execution->updated_at`
        "finished_at": row.get("finished_at").filter(|v| !v.is_null()).or_else(|| row.get("updated_at")),
        "size": row.get("size"),
        "message": message,
        "filename": row.get("filename"),
        "local_storage_deleted": parts::bool_of(row, "local_storage_deleted"),
        "has_live_s3_copies": has_live_s3_copies,
        "download_url": downloadable.then(|| format!("/download/backup/{id}")),
    }))
}

/// `ExecutionHistory::cleanupFailed()`: the failed executions of every schedule.
async fn history_cleanup_failed(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    if !ctx.is_team_admin() {
        return Err(ApiError::Unauthorized);
    }
    for id in schedule_ids(&state, &d).await? {
        pages::delete_failed_executions(&state.db, id).await?;
    }
    Ok(ok(toasts(&[("success", "Failed backups cleaned up.")])).into_response())
}

/// `ExecutionHistory::cleanupDeleted()`.
async fn history_cleanup_deleted(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    if !ctx.is_team_admin() {
        return Err(ApiError::Unauthorized);
    }
    let mut count = 0;
    for id in schedule_ids(&state, &d).await? {
        count += pages::delete_local_deleted_executions(&state.db, id).await?;
    }
    if count == 0 {
        return Ok(ok(toasts(&[(
            "info",
            "No backup entries found that are deleted from local storage.",
        )]))
        .into_response());
    }
    let message = format!("Cleaned up {count} backup entries deleted from local storage.");
    Ok(ok(toasts(&[("success", &message)])).into_response())
}

/// `ExecutionHistory::deleteExecution()`: the execution with its local file and, when selected,
/// its S3 copies. A local file that the server cannot delete keeps the execution
/// (`deleteBackupsLocally(..., throwError: true)`).
async fn history_delete(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, execution)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let d = find(&state, &ctx, &uuid).await?;
    if !ctx.is_team_admin() {
        return Err(ApiError::Unauthorized);
    }
    let input: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !confirmed(&state, &ctx, &input).await? {
        return Err(BAD_PASSWORD);
    }
    let ids = schedule_ids(&state, &d).await?;
    let text: Option<String> = sqlx::query_scalar(
        "SELECT row_to_json(e)::text FROM scheduled_database_backup_executions e WHERE e.uuid = $1 AND e.scheduled_database_backup_id = ANY($2)",
    )
    .bind(&execution)
    .bind(&ids)
    .fetch_optional(state.db.pool())
    .await
    .map_err(coolify_db::DbError::from)?;
    let Some(row) = text.and_then(|t| serde_json::from_str::<Record>(&t).ok()) else {
        return Err(ApiError::Message(StatusCode::NOT_FOUND, "Not found."));
    };
    let jobs = state.jobs.as_ref().ok_or(ApiError::NotPorted)?;
    let failed = |message: String| {
        let mut res = toasts(&[("error", &format!("Failed to delete backup: {message}"))]);
        res["deleted"] = json!(false);
        ok(res).into_response()
    };
    if let Some(file) = parts::str_of(&row, "filename").filter(|f| !f.is_empty())
        && !parts::bool_of(&row, "local_storage_deleted")
    {
        let Some(server) = server_of(&state, &d).await? else {
            return Ok(failed("The backup server is unavailable.".to_owned()));
        };
        if let Err(message) = jobs
            .try_delete_local_backups(&[file.to_owned()], &server)
            .await
        {
            return Ok(failed(message));
        }
    }
    if selected(&input, "delete_backup_s3")
        && let Err(message) = jobs.delete_s3_copies(&row).await
    {
        return Ok(failed(message));
    }
    parts::delete_execution(&state.db, parts::id_of(&row)).await?;
    let mut res = toasts(&[("success", "Backup deleted.")]);
    res["deleted"] = json!(true);
    Ok(ok(res).into_response())
}

/// `Route::get('/download/backup/{executionId}')`.
/// `s3BackupDownloadsEnabled()`.
pub(crate) async fn s3_downloads_enabled(state: &AppState) -> bool {
    match state.jobs.as_ref() {
        Some(jobs) => jobs.download_storage().await.is_some(),
        None => false,
    }
}

/// `downloadBackup` and `downloadExecution`, with `prepareBackupDownload`. The routes of both kinds check
/// the team again when the browser opens them.
async fn prepare_download(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    body: Bytes,
) -> ApiResult {
    use coolify_jobs::databases::backup_download::PreparedDownload as P;
    if !ctx.is_team_admin() {
        return Err(ApiError::Unauthorized);
    }
    let input: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let id = input
        .get("execution")
        .and_then(Value::as_i64)
        .ok_or(NOT_FOUND)?;
    let volume = input.get("type").and_then(Value::as_str) == Some("storage");
    let (row, team, server_id, stream) = if volume {
        let (row, backup) = vb::execution_by_id(&state.db, id).await?.ok_or(NOT_FOUND)?;
        let team = backup.get("team_id").and_then(Value::as_i64).unwrap_or(-1);
        let server = match vb::target_of(&state.db, &backup).await? {
            Some(t) => {
                vb::resource_server(
                    &state.db,
                    parts::str_of(&t.row, "resource_type").unwrap_or_default(),
                    t.row
                        .get("resource_id")
                        .and_then(Value::as_i64)
                        .unwrap_or(-1),
                )
                .await?
            }
            None => None,
        };
        (row, team, server, format!("/download/volume-backup/{id}"))
    } else {
        let (row, backup) = pages::execution_by_id(&state.db, id)
            .await?
            .ok_or(NOT_FOUND)?;
        let morph = parts::str_of(&backup, "database_type").unwrap_or_default();
        let database_id = backup
            .get("database_id")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let database = if morph == dbs::SERVICE_DATABASE_MORPH {
            dbs::service_database_by_id(&state.db, database_id).await?
        } else {
            match Kind::ALL.into_iter().find(|k| k.morph() == morph) {
                Some(kind) => dbs::find_of_kind(&state.db, kind, database_id).await?,
                None => None,
            }
        };
        let d = database.ok_or(NOT_FOUND)?;
        (
            row,
            d.team_id,
            d.server_id(),
            format!("/download/backup/{id}"),
        )
    };
    if team != ctx.team_id {
        return Err(NOT_FOUND);
    }
    let server = match server_id.filter(|_| !parts::bool_of(&row, "local_storage_deleted")) {
        Some(s) => coolify_db::servers::find_by_id(&state.db, s)
            .await?
            .map(|r| coolify_jobs::server::ServerInfo::from_row(&r)),
        None => None,
    };
    let jobs = state.jobs.as_ref().ok_or(ApiError::NotPorted)?;
    let outcome = jobs
        .prepare_backup_download(
            ctx.user_id,
            server.as_ref(),
            parts::str_of(&row, "filename"),
        )
        .await;
    let answer = match outcome {
        Ok(P::Stream) => json!({"open": stream}),
        Ok(P::TooMany) => toasts(&[(
            "error",
            "Too many downloads are in progress. Wait for them to finish, then try again.",
        )]),
        Ok(P::Pending { id, file }) => {
            let mut out = toasts(&[(
                "info",
                &format!("Preparing {file}. The download starts when it is ready."),
            )]);
            out["pending"] = json!(id);
            out
        }
        Err(e) => toasts(&[("error", &e)]),
    };
    Ok(ok(answer).into_response())
}

/// `checkDownloads`.
async fn check_download(Extension(ctx): Extension<AuthCtx>, Path(id): Path<String>) -> ApiResult {
    let result = coolify_jobs::databases::backup_download::take_download_result(&id, ctx.user_id);
    Ok(ok(result.unwrap_or_else(|| json!({"status": "pending"}))).into_response())
}

async fn download(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(execution): Path<String>,
) -> Response {
    match download_inner(&state, &ctx, &execution).await {
        Ok(r) => r,
        Err(_) => message(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to download backup.",
        ),
    }
}

/// The `StreamedResponse` of `streamBackupFromServer`.
fn file_response(
    read: coolify_jobs::databases::ServerFileStream,
    filename: &str,
    content_type: &str,
) -> Response {
    let base = filename.rsplit('/').next().unwrap_or(filename).to_owned();
    let stream = stream::unfold(read, |mut read| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match read.stdout.read(&mut buf).await {
            Ok(0) | Err(_) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(Bytes::from(buf)), read))
            }
        }
    });
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{base}\""),
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

/// `HasS3Replicas::s3Download()`: a download of the first live copy in a usable storage, the
/// primary storage first: a redirect to a short-lived presigned URL for S3, else a stream through
/// coolify-rs. `None` when no such copy exists.
async fn s3_download(
    state: &AppState,
    storages: &mut [Record],
    primary: Option<i64>,
    filename: &str,
) -> Result<Option<Response>, ApiError> {
    storages.sort_by_key(|s| i32::from(Some(parts::id_of(s)) != primary));
    let Some(enc) = state.encrypter.as_ref() else {
        return Ok(None);
    };
    for storage in storages.iter() {
        if !coolify_jobs::databases::storage_type::is_s3(storage) {
            if let Some(download) = streamed_download(state, storage, filename).await {
                return Ok(Some(download));
            }
            continue;
        }
        // The upload copies the file to "<bucket><backup directory>/", so the object key is the local file path.
        let target = S3Target::from_row(enc, storage).map_err(|_| ApiError::Internal)?;
        // `FileDownloadStorageService::LINK_TTL_MINUTES`.
        let url = target
            .presigned_get(filename.trim_start_matches('/'), 15 * 60)
            .map_err(|_| ApiError::Internal)?;
        return Ok(Some(Redirect::to(&url).into_response()));
    }
    Ok(None)
}

/// `HasS3Replicas::streamedDownload()`: a download through coolify-rs from an SFTP, FTPS or
/// WebDAV storage, or `None` when the storage is unreachable or has no such file. The response
/// sends only the size that the storage reported, so the browser sees a cut-off download as failed.
async fn streamed_download(state: &AppState, storage: &Record, filename: &str) -> Option<Response> {
    let jobs = state.jobs.as_ref()?;
    let path = filename.trim_matches('/').to_owned();
    let mut disk = jobs.file_storage(storage).await.ok()?.disk().ok()?;
    let size = match disk.entry(jobs, &path).await {
        Ok(Some(entry)) if !entry.is_dir => entry.size?,
        _ => return None,
    };
    let download = disk.download(jobs, &path).await.ok()?;
    let base = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let stream = stream::unfold((download, size), |(mut download, left)| async move {
        if left == 0 {
            return None;
        }
        match download.chunk().await {
            Ok(Some(mut chunk)) => {
                // Never more than the size that the storage reported.
                chunk.truncate(usize::try_from(left).unwrap_or(usize::MAX).min(chunk.len()));
                let sent = chunk.len() as u64;
                Some((
                    Ok::<_, std::io::Error>(Bytes::from(chunk)),
                    (download, left - sent),
                ))
            }
            Ok(None) => None,
            Err(e) => Some((Err(std::io::Error::other(e)), (download, 0))),
        }
    });
    Some(
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CONTENT_LENGTH, size.to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{base}\""),
                ),
            ],
            Body::from_stream(stream),
        )
            .into_response(),
    )
}

/// `Route::get('/download/volume-backup/{executionId}')`.
async fn download_volume(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(execution): Path<String>,
) -> Response {
    match download_volume_inner(&state, &ctx, &execution).await {
        Ok(r) => r,
        Err(_) => message(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to download backup.",
        ),
    }
}

async fn download_volume_inner(
    state: &AppState,
    ctx: &AuthCtx,
    execution: &str,
) -> Result<Response, ApiError> {
    let id = execution.parse::<i64>().map_err(|_| ApiError::Internal)?;
    let (row, backup) = vb::execution_by_id(&state.db, id)
        .await?
        .ok_or(ApiError::Internal)?;
    let Some(team) = backup.get("team_id").and_then(Value::as_i64) else {
        return Ok(message(StatusCode::NOT_FOUND, "Team not found."));
    };
    // 4.7.7: `can('update', $backup->targetResource())` instead of an admin of the team.
    let resource = match vb::target_of(&state.db, &backup).await? {
        Some(target) => {
            vb::resource_access(
                &state.db,
                parts::str_of(&target.row, "resource_type").unwrap_or_default(),
                target
                    .row
                    .get("resource_id")
                    .and_then(Value::as_i64)
                    .unwrap_or(-1),
            )
            .await?
        }
        None => None,
    };
    if !resource
        .as_ref()
        .is_some_and(|r| can_update_resource(ctx, r))
    {
        return Ok(message(
            StatusCode::FORBIDDEN,
            "You need write access on this resource to download its backups.",
        ));
    }
    const NOT_LOCAL: &str = "Backup not found locally on the server.";
    let filename = parts::str_of(&row, "filename")
        .unwrap_or_default()
        .to_owned();
    if filename.is_empty() {
        return Ok(message(StatusCode::NOT_FOUND, NOT_LOCAL));
    }
    let local_deleted = parts::bool_of(&row, "local_storage_deleted");
    let mut server = None;
    if !local_deleted
        && let Some(target) = vb::target_of(&state.db, &backup).await?
        && let Some(server_id) = vb::resource_server(
            &state.db,
            parts::str_of(&target.row, "resource_type").unwrap_or_default(),
            target
                .row
                .get("resource_id")
                .and_then(Value::as_i64)
                .unwrap_or(-1),
        )
        .await?
    {
        server = coolify_db::servers::find_by_id(&state.db, server_id)
            .await?
            .map(|r| coolify_jobs::server::ServerInfo::from_row(&r));
    }
    if let Some(server) = &server {
        let jobs = state.jobs.as_ref().ok_or(ApiError::NotPorted)?;
        match jobs.read_server_file(server, &filename).await {
            Ok(Some(read)) => return Ok(file_response(read, &filename, "application/gzip")),
            Ok(None) => {}
            Err(_) => return Err(ApiError::Internal),
        }
    }
    let mut storages = vb::live_storages(&state.db, id, team).await?;
    if let Some(link) = s3_download(
        state,
        &mut storages,
        row.get("s3_storage_id").and_then(Value::as_i64),
        &filename,
    )
    .await?
    {
        return Ok(link);
    }
    if !local_deleted && server.is_none() {
        return Ok(message(StatusCode::NOT_FOUND, "Server not found."));
    }
    Ok(message(StatusCode::NOT_FOUND, NOT_LOCAL))
}

fn message(code: StatusCode, text: &str) -> Response {
    PhpJson(code, json!({"message": text})).into_response()
}

/// `can('update', $resource)` of the resource a volume backup belongs to. The session's access
/// covers the current team only, so a resource of another team is refused.
fn can_update_resource(ctx: &AuthCtx, r: &vb::ResourceAccess) -> bool {
    use coolify_domain::AccessLevel;
    if r.team_id != ctx.team_id {
        return false;
    }
    if r.instance_database && r.team_id == coolify_domain::ROOT_TEAM_ID {
        return ctx.can_instance_database(AccessLevel::Write);
    }
    ctx.can_resource(AccessLevel::Write, Some(r.environment_id), &r.uuid)
}

async fn download_inner(
    state: &AppState,
    ctx: &AuthCtx,
    execution: &str,
) -> Result<Response, ApiError> {
    let Some(id) = execution.parse::<i64>().ok() else {
        return Err(ApiError::Internal);
    };
    let Some((row, backup)) = pages::execution_by_id(&state.db, id).await? else {
        return Err(ApiError::Internal);
    };
    let morph = parts::str_of(&backup, "database_type").unwrap_or_default();
    let database_id = backup
        .get("database_id")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let database = if morph == dbs::SERVICE_DATABASE_MORPH {
        dbs::service_database_by_id(&state.db, database_id).await?
    } else {
        let Some(kind) = Kind::ALL.into_iter().find(|k| k.morph() == morph) else {
            return Ok(message(StatusCode::NOT_FOUND, "Team not found."));
        };
        dbs::find_of_kind(&state.db, kind, database_id).await?
    };
    let team_id = database.as_ref().map(|d| d.team_id);
    let Some(team) = team_id else {
        return Ok(message(StatusCode::NOT_FOUND, "Team not found."));
    };
    // 4.7.7: `can('manageBackups', $database)` (write access on it) instead of an admin of the
    // team. The session's access covers the current team only.
    if team != ctx.team_id
        || !database
            .as_ref()
            .is_some_and(|d| ctx.can_db(coolify_domain::AccessLevel::Write, d))
    {
        return Ok(message(
            StatusCode::FORBIDDEN,
            "You need write access on this database to download its backups.",
        ));
    }
    let filename = parts::str_of(&row, "filename")
        .unwrap_or_default()
        .to_owned();
    if !parts::bool_of(&row, "local_storage_deleted")
        && !filename.is_empty()
        && let Some(d) = &database
        && let Some(server) = server_of(state, d).await?
    {
        let jobs = state.jobs.as_ref().ok_or(ApiError::NotPorted)?;
        match jobs.read_server_file(&server, &filename).await {
            Ok(Some(read)) => {
                return Ok(file_response(read, &filename, "application/octet-stream"));
            }
            Ok(None) => {}
            Err(_) => return Err(ApiError::Internal),
        }
    }
    if let Some(team) = team_id
        && !filename.is_empty()
    {
        let primary = backup.get("s3_storage_id").and_then(Value::as_i64);
        let mut storages =
            pages::live_replica_storages(&state.db, parts::id_of(&row), team).await?;
        if let Some(link) = s3_download(state, &mut storages, primary, &filename).await? {
            return Ok(link);
        }
    }
    if parts::bool_of(&backup, "disable_local_backup") && parts::bool_of(&backup, "save_s3") {
        return Ok(message(
            StatusCode::NOT_FOUND,
            "Backup not available locally, but available on S3.",
        ));
    }
    Ok(message(
        StatusCode::NOT_FOUND,
        "Backup not found locally on the server.",
    ))
}

#[cfg(test)]
mod tests {
    use super::{history_order, history_sort};

    /// v4.7.9 `ExecutionHistory::sortExecutions()`: only the sort columns and directions.
    #[test]
    fn execution_history_sorts_on_known_columns() {
        assert_eq!(history_sort("size_desc"), Some(("size", "DESC")));
        assert_eq!(history_sort("schedule_asc"), Some(("schedule", "ASC")));
        assert_eq!(history_sort("target_asc"), None);
        assert_eq!(history_sort("size_sideways"), None);
        assert_eq!(history_sort("started"), None);
        assert_eq!(
            history_order("started", "ASC"),
            "e.created_at ASC, e.id DESC"
        );
        assert_eq!(
            history_order("status", "DESC"),
            "e.status DESC, e.created_at DESC, e.id DESC"
        );
        assert!(
            history_order("size", "ASC")
                .starts_with("CAST(NULLIF(e.size::text, '') AS BIGINT) ASC, ")
        );
    }
}
