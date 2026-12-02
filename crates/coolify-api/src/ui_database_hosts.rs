//! Database host pages of the web UI (ADR 0016). Coolify has no database hosts, so none of this is a port:
//! it is coolify-rs's own, behind the session guard like every `/ui/...` endpoint (cookie, CSRF on writes,
//! forced reset and team two-factor gates). Every route answers 404 while the feature is off, so the UI adds
//! nothing. Servers are the session team's: another team's server is not found.
//!
//! Endpoints:
//! - `GET /ui/database-hosts/nav`: the feature is on; whether the session may manage hosts.
//! - `GET /ui/database-hosts`: the team's database hosts.
//! - `GET /ui/database-hosts/eligible-servers` (owners and admins): the team's servers, and why each one
//!   cannot become a database host.
//! - `POST /ui/database-hosts/preflight` `{server}` (owners and admins): installs or updates the agent, then
//!   checks the server. 202 with the task.
//! - `GET /ui/database-hosts/{server}/status`: whether the server is a database host or could become one,
//!   for its menu.
//! - `GET /ui/database-hosts/{server}/jobs?page=`: the server's tasks, newest first.
//! - `GET /ui/database-hosts/{server}/jobs/{id}?after=`: one task and its log lines after line `after`.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use coolify_db::servers::ServerRow;
use coolify_dbhost_control::eligibility::{self, Reason};
use coolify_dbhost_control::records::{self, Actor};
use coolify_dbhost_control::{DbHosts, StartError};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::audit::Meta;
use crate::auth::AuthCtx;
use crate::response::{ApiError, ApiResult, PhpJson, ok};
use crate::state::AppState;

/// Tasks on one page of the Activity list.
const PER_PAGE: i64 = 20;
/// Log lines in one answer; the page asks again for the rest.
const LINES_PER_READ: i64 = 500;

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/ui/database-hosts/nav", get(nav))
        .route("/ui/database-hosts", get(list))
        .route("/ui/database-hosts/eligible-servers", get(eligible))
        .route("/ui/database-hosts/preflight", post(preflight))
        .route("/ui/database-hosts/{server}/status", get(status))
        .route("/ui/database-hosts/{server}/jobs", get(jobs))
        .route("/ui/database-hosts/{server}/jobs/{id}", get(job))
        .route_layer(from_fn_with_state(state, crate::session::ui_guard))
}

fn message(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Status(status, json!({ "message": message.into() }))
}

fn hosts(state: &AppState) -> Result<&DbHosts, ApiError> {
    state.dbhosts.as_ref().ok_or_else(|| {
        message(
            StatusCode::NOT_FOUND,
            "Database hosts are switched off on this instance.",
        )
    })
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    tracing::error!(error = %e, "database hosts request failed");
    ApiError::Internal
}

fn team_admin(ctx: &AuthCtx) -> Result<(), ApiError> {
    if ctx.is_team_admin() {
        Ok(())
    } else {
        Err(message(
            StatusCode::FORBIDDEN,
            "Only team owners and admins can manage database hosts.",
        ))
    }
}

async fn server(state: &AppState, ctx: &AuthCtx, uuid: &str) -> Result<ServerRow, ApiError> {
    coolify_db::servers::find(&state.db, ctx.team_id, uuid)
        .await?
        .ok_or_else(|| message(StatusCode::NOT_FOUND, "Server not found."))
}

fn text(row: &ServerRow, key: &str) -> Value {
    row.record
        .get(key)
        .filter(|v| v.is_string())
        .cloned()
        .unwrap_or(Value::Null)
}

fn reasons_json(reasons: &[Reason]) -> Value {
    reasons
        .iter()
        .map(|r| json!({ "code": r, "message": r.message() }))
        .collect()
}

async fn nav(State(state): State<AppState>, Extension(ctx): Extension<AuthCtx>) -> ApiResult {
    hosts(&state)?;
    Ok(ok(json!({ "enabled": true, "admin": ctx.is_team_admin() })).into_response())
}

async fn list(State(state): State<AppState>, Extension(ctx): Extension<AuthCtx>) -> ApiResult {
    let db = hosts(&state)?.db();
    let mut out = Vec::new();
    for host in records::hosts(db, ctx.team_id).await.map_err(internal)? {
        let Some(row) = coolify_db::servers::find_by_id(&state.db, host.server_id).await? else {
            continue;
        };
        let mut v = serde_json::to_value(&host).map_err(internal)?;
        v["server"] = json!({
            "uuid": row.uuid,
            "name": text(&row, "name"),
            "ip": text(&row, "ip"),
        });
        out.push(v);
    }
    Ok(ok(json!({ "hosts": out, "admin": ctx.is_team_admin() })).into_response())
}

async fn eligible(State(state): State<AppState>, Extension(ctx): Extension<AuthCtx>) -> ApiResult {
    hosts(&state)?;
    team_admin(&ctx)?;
    let enrolled = crate::database_hosts::enrolled(&state).await?;
    let mut out = Vec::new();
    for row in coolify_db::servers::list_by_name(&state.db, ctx.team_id).await? {
        let reasons =
            eligibility::reasons(&crate::database_hosts::candidate(&state, &row, &enrolled).await?);
        out.push(json!({
            "uuid": row.uuid,
            "name": text(&row, "name"),
            "ip": text(&row, "ip"),
            "eligible": reasons.is_empty(),
            "reasons": reasons_json(&reasons),
        }));
    }
    Ok(ok(json!({ "servers": out })).into_response())
}

#[derive(Deserialize)]
struct PreflightInput {
    #[serde(default)]
    server: String,
}

async fn preflight(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: Meta,
    Json(input): Json<PreflightInput>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &input.server).await?;
    let enrolled = crate::database_hosts::enrolled(&state).await?;
    let reasons =
        eligibility::reasons(&crate::database_hosts::candidate(&state, &row, &enrolled).await?);
    if !reasons.is_empty() {
        return Err(ApiError::Status(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "message": "This server cannot become a database host.",
                "reasons": reasons_json(&reasons),
            }),
        ));
    }
    let actor = Actor {
        team_id: ctx.team_id,
        user_id: Some(ctx.user_id),
        ip: meta.ip,
        user_agent: meta.user_agent,
    };
    match dbhosts.start_preflight(&actor, row.id).await {
        Ok(job) => Ok(accepted(json!({ "job": job }))),
        Err(StartError::Busy) => Err(message(StatusCode::CONFLICT, StartError::Busy.to_string())),
        Err(StartError::Unavailable(reason)) => {
            Err(message(StatusCode::SERVICE_UNAVAILABLE, reason))
        }
        Err(StartError::Db(e)) => Err(internal(e)),
    }
}

fn accepted(v: Value) -> Response {
    PhpJson(StatusCode::ACCEPTED, v).into_response()
}

async fn status(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    let db = hosts(&state)?.db();
    let row = server(&state, &ctx, &uuid).await?;
    let host = records::host_for_server(db, row.id)
        .await
        .map_err(internal)?;
    let enrolled = crate::database_hosts::enrolled(&state).await?;
    let reasons =
        eligibility::reasons(&crate::database_hosts::candidate(&state, &row, &enrolled).await?);
    Ok(ok(json!({
        "host": host,
        "eligible": reasons.is_empty(),
        "reasons": reasons_json(&reasons),
        "admin": ctx.is_team_admin(),
    }))
    .into_response())
}

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default)]
    page: Option<i64>,
}

async fn jobs(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    let row = server(&state, &ctx, &uuid).await?;
    let page = q.page.unwrap_or(1).max(1);
    let (list, total) = records::list(dbhosts.db(), row.id, page, PER_PAGE)
        .await
        .map_err(internal)?;
    for job in &list {
        dbhosts.ensure_following(job);
    }
    Ok(ok(json!({
        "jobs": list,
        "total": total,
        "page": page,
        "per_page": PER_PAGE,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct LinesQuery {
    #[serde(default)]
    after: Option<i32>,
}

async fn job(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, id)): Path<(String, String)>,
    Query(q): Query<LinesQuery>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    let row = server(&state, &ctx, &uuid).await?;
    let not_found = || message(StatusCode::NOT_FOUND, "Task not found.");
    if !coolify_dbhost::protocol::is_id(&id) {
        return Err(not_found());
    }
    let job = records::find(dbhosts.db(), &id)
        .await
        .map_err(internal)?
        .filter(|j| j.server_id == row.id)
        .ok_or_else(not_found)?;
    dbhosts.ensure_following(&job);
    let after = q.after.unwrap_or(0).max(0);
    let lines = records::lines(dbhosts.db(), &id, after, LINES_PER_READ)
        .await
        .map_err(internal)?;
    let next = lines.last().map_or(after, |l| l.seq);
    Ok(ok(json!({ "job": job, "lines": lines, "next": next })).into_response())
}
