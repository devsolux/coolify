//! The Backups page of a database host: its backups, the restorable period, and the actions on them.
//!
//! - `GET /ui/database-hosts/{server}/backups`: each repository in use (on this server, in S3), its state and its
//!   backups, newest first, and the backup status: targets, the last success and check, the schedule, and whether a
//!   copy of the backup key is confirmed. The last read answers with its age when the host cannot be reached.
//! - `GET /ui/database-hosts/{server}/backups/pitr`: the restorable period of PostgreSQL per repository, and of
//!   MySQL. Kept like the list.
//! - `GET /ui/database-hosts/{server}/backups/{run}`: one backup's parts, sizes and errors, and where it is
//!   stored; `latest` is the newest. Read each time, never kept.
//! - `POST /ui/database-hosts/{server}/backups/run`, `/verify` `{run?}`, `/sync`, `/free-space`, `/unpause`
//!   (owners and admins): back up now, check and test-restore, copy to S3, remove old backups until enough of the
//!   disk is free, let go of a Redis a backup froze. 202 with the task.
//! - `POST /ui/database-hosts/{server}/backups/key-saved` (owners and admins): records that the backup key was
//!   copied to a safe place outside the server. The key itself never reaches coolify-rs. 202 with the task.

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use coolify_dbhost::backup::valid_run;
use coolify_dbhost::protocol::{Action, Request};
use coolify_dbhost_control::service::{Task, new_id};
use serde::Deserialize;
use serde_json::json;

use super::{
    accepted, actor, call_error, changeable, host_of, hosts, message, observed, server, start_error,
};
use crate::audit::Meta;
use crate::auth::AuthCtx;
use crate::response::{ApiResult, ok};
use crate::state::AppState;

pub(super) async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    observed(&state, &ctx, &uuid, "backups", Action::Backups).await
}

pub(super) async fn pitr(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    observed(&state, &ctx, &uuid, "pitr", Action::Pitr).await
}

pub(super) async fn show(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, run)): Path<(String, String)>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    if run != "latest" && !valid_run(&run) {
        return Err(message(StatusCode::NOT_FOUND, "No backup found."));
    }
    let row = server(&state, &ctx, &uuid).await?;
    host_of(dbhosts, &row).await?;
    let backup = dbhosts
        .read(
            row.id,
            &Request::new(new_id(), Action::BackupShow).arg("run", run.as_str()),
        )
        .await
        .map_err(call_error)?;
    // What a restore can take from it: the rule is the agent's, so the page offers nothing it would refuse.
    let restorable = backup["items"]
        .as_array()
        .map(|items| coolify_dbhost::restore::restorable(items))
        .unwrap_or_default();
    Ok(ok(json!({ "backup": backup, "restorable": restorable })).into_response())
}

#[derive(Deserialize, Default)]
pub(super) struct VerifyInput {
    #[serde(default)]
    run: Option<String>,
}

async fn start(state: &AppState, ctx: &AuthCtx, uuid: &str, meta: Meta, task: Task) -> ApiResult {
    let (row, _) = changeable(state, ctx, uuid).await?;
    let job = hosts(state)?
        .start(&actor(ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

pub(super) async fn run(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
) -> ApiResult {
    start(&state, &ctx, &uuid, meta, Task::new(Action::BackupRun)).await
}

pub(super) async fn verify(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
    body: axum::body::Bytes,
) -> ApiResult {
    // No body, or an empty one, checks the newest backup.
    let input: VerifyInput = if body.is_empty() {
        VerifyInput::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| super::invalid(&[(Some("run".into()), "That is not a backup.".into())]))?
    };
    let mut task = Task::new(Action::BackupVerify);
    if let Some(run) = input.run.filter(|r| !r.is_empty() && r != "latest") {
        if !valid_run(&run) {
            return Err(super::invalid(&[(
                Some("run".into()),
                "That is not a backup.".into(),
            )]));
        }
        task.args.insert("run".into(), json!(run));
        task.summary = json!({ "run": run });
    }
    start(&state, &ctx, &uuid, meta, task).await
}

pub(super) async fn sync(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
) -> ApiResult {
    start(&state, &ctx, &uuid, meta, Task::new(Action::BackupSync)).await
}

pub(super) async fn free_space(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
) -> ApiResult {
    start(
        &state,
        &ctx,
        &uuid,
        meta,
        Task::new(Action::BackupFreeSpace),
    )
    .await
}

pub(super) async fn unpause(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
) -> ApiResult {
    start(&state, &ctx, &uuid, meta, Task::new(Action::BackupUnpause)).await
}

pub(super) async fn key_saved(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
) -> ApiResult {
    start(&state, &ctx, &uuid, meta, Task::new(Action::KeySaved)).await
}
