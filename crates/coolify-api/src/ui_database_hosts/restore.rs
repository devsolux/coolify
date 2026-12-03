//! Restores, exports and imports on a database host.
//!
//! - `POST /ui/database-hosts/{server}/restores/check` `{item, run?, from?, as?, until?, with_accounts?}` (owners and
//!   admins): what a restore would do: the review (what is replaced, the safety copy, how long it may take, how to
//!   undo it) and what to type to confirm. 422 with per-field errors.
//! - `POST /ui/database-hosts/{server}/restores` with the same body and `{confirm, password}` (owners and admins,
//!   password): starts the restore. 202 with the task; its result names the safety copies, which "Restore Safety
//!   Copy" restores.
//! - `POST /ui/database-hosts/{server}/databases/{project}/{engine}/export` `{database}` (owners and admins): a dump of
//!   one database of the project into the server's exports directory. 202 with the task; its result names the file.
//! - `GET /ui/database-hosts/{server}/exports/{file}` (owners and admins): the file, streamed from the server through
//!   coolify-rs. The server's maintenance window removes exports after seven days.
//! - `POST /ui/database-hosts/{server}/imports/uploads` (owners and admins): the dump of an import, one file or
//!   Dropzone chunks as Coolify's database import sends them. The finished file is copied to the server, and the
//!   answer names it (`upload`); coolify-rs keeps no copy.
//! - `POST /ui/database-hosts/{server}/databases/{project}/{engine}/import` `{database, upload, confirm}` (owners and
//!   admins): loads the uploaded dump into the database, after a safety copy when it exists; `confirm` is the
//!   database's name. 202 with the task. The server removes the uploaded file however the import ends.

use axum::body::{Body, Bytes};
use axum::extract::{Multipart, Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::Utc;
use coolify_dbhost::projects::Engine;
use coolify_dbhost::protocol::{Action, Request};
use coolify_dbhost::restore::{Part, Spec, restorable, review, valid_export_file};
use coolify_dbhost_control::service::{Task, new_id};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::databases::project_path;
use super::{accepted, actor, call_error, changeable, hosts, invalid, message, start_error};
use crate::audit::Meta;
use crate::auth::AuthCtx;
use crate::response::{ApiError, ApiResult, created, ok};
use crate::routes::database_more::{Upload, receive_upload};
use crate::state::AppState;

/// The fields of a restore, as the agent reads them.
const SPEC_KEYS: [&str; 6] = ["item", "run", "from", "as", "until", "with_accounts"];

/// The spec of a restore request, with the rules the agent has for a request; 422 with the field it would refuse.
fn spec_of(body: &Map<String, Value>) -> Result<Spec, ApiError> {
    let args: Map<String, Value> = body
        .iter()
        .filter(|(k, v)| SPEC_KEYS.contains(&k.as_str()) && !v.is_null() && *v != "")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let refused =
        |r: coolify_dbhost::restore::Refusal| invalid(&[(Some(r.field.to_owned()), r.message)]);
    let spec = Spec::from_args(&args, Utc::now()).map_err(refused)?;
    spec.check_request().map_err(refused)?;
    Ok(spec)
}

/// Whether what the restore writes exists now, for the review; a host that cannot be read counts as "it exists",
/// so the review never leaves out the safety copy.
async fn exists(state: &AppState, server_id: i64, spec: &Spec) -> bool {
    let Ok(dbhosts) = hosts(state) else {
        return true;
    };
    let read = dbhosts
        .read(
            server_id,
            &Request::new(new_id(), Action::Databases).arg("all", true),
        )
        .await;
    let Ok(data) = read else {
        return true;
    };
    match &spec.part {
        Part::MysqlDatabase(_) | Part::PostgresqlDatabase(_) => {
            let engine = spec.part.engine().unwrap_or_default();
            let written = spec.written().unwrap_or_default();
            data["all"].as_array().is_some_and(|all| {
                all.iter()
                    .any(|d| d["engine"] == engine && d["database"] == written)
            })
        }
        Part::Redis(name) => data["rows"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["engine"] == "redis" && r["project"] == name.as_str())
        }),
        _ => true,
    }
}

/// The size of the parts the restore loads, from the backup it starts from, for "how long it may take". `Err` when
/// that backup was read and does not hold the part: the review says so before anything starts.
async fn bytes(state: &AppState, server_id: i64, spec: &Spec) -> Result<Option<u64>, ApiError> {
    let item = spec.part.item();
    let run = spec.run.clone().unwrap_or_else(|| "latest".to_owned());
    let Ok(dbhosts) = hosts(state) else {
        return Ok(None);
    };
    let Ok(backup) = dbhosts
        .read(
            server_id,
            &Request::new(new_id(), Action::BackupShow).arg("run", run.as_str()),
        )
        .await
    else {
        return Ok(None);
    };
    let Some(items) = backup["items"].as_array() else {
        return Ok(None);
    };
    let found = restorable(items).into_iter().find(|r| r.item == item);
    // A point in time picks its own backup, and the whole PostgreSQL server restores from its physical backups.
    let picks_its_own = spec.until.is_some() || matches!(spec.part, Part::PostgresqlServer);
    if found.is_none() && spec.run.is_some() && !picks_its_own {
        return Err(invalid(&[(
            Some("run".into()),
            format!("That backup holds no {}.", part_name(&spec.part)),
        )]));
    }
    Ok(found.and_then(|r| r.size).filter(|n| *n > 0))
}

/// A part as a sentence names it.
fn part_name(part: &Part) -> String {
    match part {
        Part::MysqlServer => "MySQL databases".into(),
        Part::MysqlDatabase(db) => format!("MySQL database {db}"),
        Part::PostgresqlServer => "PostgreSQL server".into(),
        Part::PostgresqlDatabase(db) => format!("PostgreSQL database {db}"),
        Part::Redis(name) => format!("Redis of {name}"),
        Part::Everything => "databases".into(),
    }
}

pub(super) async fn check(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    Json(body): Json<Map<String, Value>>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let spec = spec_of(&body)?;
    let (exists, bytes) = tokio::join!(exists(&state, row.id, &spec), bytes(&state, row.id, &spec));
    let r = review(&spec, exists, bytes?);
    Ok(ok(json!({
        "spec": spec.args(),
        "confirmation": spec.confirmation(),
        "review": {
            "changes": r.changes,
            "safety": r.safety,
            "duration": r.duration,
            "undo": r.undo,
            "confirm": r.confirm,
        },
    }))
    .into_response())
}

pub(super) async fn start(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
    Json(body): Json<Map<String, Value>>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let spec = spec_of(&body)?;
    let expected = spec.confirmation();
    let confirm = body.get("confirm").and_then(Value::as_str).unwrap_or("");
    if confirm != expected {
        return Err(invalid(&[(
            Some("confirm".into()),
            format!("Type {expected} to confirm."),
        )]));
    }
    let password = body.get("password").and_then(Value::as_str);
    if !crate::ui::password_confirmed(&state, ctx.user_id, password).await? {
        return Err(invalid(&[(
            Some("password".into()),
            "The provided password is incorrect.".into(),
        )]));
    }
    let mut task = Task::new(Action::Restore);
    task.args = spec.args();
    task.summary = Value::Object(spec.args());
    task.confirm = Some(expected);
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

/// Export and import work with one database of MySQL or PostgreSQL; a Redis is in the backups.
fn dump_engine(project: &str, engine: &str) -> Result<Engine, ApiError> {
    match project_path(project, engine)? {
        e @ (Engine::Mysql | Engine::Postgresql) => Ok(e),
        Engine::Redis => Err(message(
            StatusCode::NOT_FOUND,
            "Export and import work with MySQL and PostgreSQL; a Redis is in the backups.",
        )),
    }
}

#[derive(Deserialize)]
pub(super) struct ExportInput {
    #[serde(default)]
    database: String,
}

pub(super) async fn export(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project, engine)): Path<(String, String, String)>,
    meta: Meta,
    Json(input): Json<ExportInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let engine = dump_engine(&project, &engine)?;
    if input.database.is_empty() {
        return Err(invalid(&[(
            Some("database".into()),
            "Choose the database to export.".into(),
        )]));
    }
    let mut task = Task::new(Action::DatabaseExport);
    task.args.insert("project".into(), json!(project));
    task.args.insert("engine".into(), json!(engine));
    task.args.insert("database".into(), json!(input.database));
    task.summary = json!({ "project": project, "engine": engine, "database": input.database });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

/// The bytes of a download, and an error when the server's stream ends before them, so the browser never keeps a
/// file that is cut short.
fn body(read: coolify_dbhost_control::transport::Output, size: u64) -> Body {
    Body::from_stream(futures_util::stream::unfold(
        (read, size),
        |(mut read, left)| async move {
            use tokio::io::AsyncReadExt as _;
            if left == 0 {
                return None;
            }
            let want = usize::try_from(left.min(64 * 1024)).unwrap_or(64 * 1024);
            let mut buf = vec![0u8; want];
            match read.read(&mut buf).await {
                Ok(0) => Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the server's stream ended early",
                    )),
                    (read, 0),
                )),
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(Bytes::from(buf)), (read, left - n as u64)))
                }
                Err(e) => Some((Err(e), (read, 0))),
            }
        },
    ))
}

pub(super) async fn download(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, file)): Path<(String, String)>,
    meta: Meta,
) -> Result<Response, ApiError> {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    if !valid_export_file(&file) {
        return Err(message(StatusCode::NOT_FOUND, "There is no such export."));
    }
    let dbhosts = hosts(&state)?;
    let (size, read) = dbhosts
        .download_export(row.id, &file)
        .await
        .map_err(call_error)?;
    let _ = coolify_dbhost_control::records::audit(
        dbhosts.db(),
        &actor(&ctx, meta),
        row.id,
        "export_download",
        &file,
        "started",
    )
    .await;
    let content_type = if file.ends_with(".sql.gz") {
        "application/gzip"
    } else {
        "application/octet-stream"
    };
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, size)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{file}\""),
        )
        .header("X-Accel-Buffering", "no")
        .body(body(read, size))
        .map_err(|_| ApiError::Internal)?;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // The bytes are the host's: a page of coolify-rs must never be able to load them as a script.
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// A dump an import reads: MySQL as SQL, gzipped or not; PostgreSQL in the custom format. The server checks the
/// content.
fn dump_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".sql", ".sql.gz", ".gz", ".dump", ".pgdump"]
        .iter()
        .any(|ext| lower.strip_suffix(ext).is_some_and(|stem| !stem.is_empty()))
}

pub(super) async fn upload(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    mut multipart: Multipart,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let received = match receive_upload(&state, &mut multipart, dump_name).await? {
        Upload::Chunk { upload_id, done } => {
            return Ok(
                ok(json!({ "upload_id": upload_id, "done": done, "status": true })).into_response(),
            );
        }
        Upload::Done(received) => received,
    };
    let size = std::fs::metadata(&received.path).map_or(received.size, |m| m.len());
    let upload = hosts(&state)?
        .upload_import(row.id, &received.path)
        .await
        .map_err(call_error)?;
    // The file is on the server now; coolify-rs keeps no copy.
    let filename = received.original.clone();
    drop(received);
    Ok(created(json!({ "upload": upload, "filename": filename, "size": size })).into_response())
}

#[derive(Deserialize)]
pub(super) struct ImportInput {
    #[serde(default)]
    database: String,
    #[serde(default)]
    upload: String,
    #[serde(default)]
    confirm: String,
}

pub(super) async fn import(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project, engine)): Path<(String, String, String)>,
    meta: Meta,
    Json(input): Json<ImportInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let engine = dump_engine(&project, &engine)?;
    if input.database.is_empty() {
        return Err(invalid(&[(
            Some("database".into()),
            "Choose the database to import into.".into(),
        )]));
    }
    if coolify_dbhost::restore::import_path(&input.upload).is_none() {
        return Err(invalid(&[(
            Some("upload".into()),
            "Upload the dump first.".into(),
        )]));
    }
    if input.confirm != input.database {
        return Err(invalid(&[(
            Some("confirm".into()),
            "Type the database name to confirm.".into(),
        )]));
    }
    let mut task = Task::new(Action::DatabaseImport);
    task.args.insert("project".into(), json!(project));
    task.args.insert("engine".into(), json!(engine));
    task.args.insert("database".into(), json!(input.database));
    task.args.insert("upload".into(), json!(input.upload));
    task.confirm = Some(input.confirm);
    task.summary = json!({ "project": project, "engine": engine, "database": input.database });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

#[cfg(test)]
mod tests {
    use super::dump_name;

    #[test]
    fn an_import_takes_the_dumps_an_export_writes_and_plain_sql() {
        for ok in [
            "shop-mysql-20261203T101500Z.sql.gz",
            "shop-postgresql-20261203T101500Z.pgdump",
            "shop.sql",
            "shop.dump",
            "SHOP.SQL",
        ] {
            assert!(dump_name(ok), "{ok}");
        }
        for wrong in [".sql", "shop.zip", "shop.tar.gz.exe", "shop", "shop.bson"] {
            assert!(!dump_name(wrong), "{wrong}");
        }
    }
}
