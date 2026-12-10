//! Database host pages of the web UI (ADR 0016). Coolify has no database hosts, so none of this is a port:
//! it is coolify-rs's own, behind the session guard like every `/ui/...` endpoint (cookie, CSRF on writes,
//! forced reset and team two-factor gates). Every route answers 404 while the feature is off, so the UI adds
//! nothing. Servers are the session team's: another team's server is not found.
//!
//! Endpoints:
//! - `GET /ui/database-hosts/nav`: the feature is on; whether the session may manage hosts; the servers of the
//!   team's hosts, for the server menu.
//! - `GET /ui/database-hosts`: the team's database hosts, each with a summary of its last overview: the engines and
//!   their versions, the open problems, the last backup and the next maintenance window.
//! - `GET /ui/database-hosts/eligible-servers` (owners and admins): the team's servers, and why each one
//!   cannot become a database host.
//! - `POST /ui/database-hosts/preflight` `{server}` (owners and admins): installs or updates the agent, then
//!   checks the server. 202 with the task.
//! - `GET /ui/database-hosts/{server}/status`: whether the server is a database host or could become one,
//!   for its menu.
//! - `GET /ui/database-hosts/{server}/jobs?page=&state=&action=`: the server's tasks, newest first, with who started
//!   each; `state` is `active`, `succeeded` or `failed`, `action` one task kind. With the kinds the server has run.
//! - `GET /ui/database-hosts/{server}/jobs/{id}?after=`: one task and its log lines after line `after`.
//! - `GET /ui/database-hosts/{server}/jobs/{id}/log`: the task's whole log as a text file, streamed, and cut after
//!   32 MiB.
//! - `GET /ui/database-hosts/{server}/ca.pem`: the certificate of the host's CA, which clients verify the database
//!   servers with. Public material, so every member may download it.
//! - `GET /ui/database-hosts/form`: how the settings appear in the forms: groups, labels, help, controls.
//! - `GET /ui/database-hosts/setup?server=` (owners and admins): what "Make Database Host" starts from on a checked
//!   server: its hardware, what the agent can set up, coolify-rs's address as the server sees it, the matching
//!   profile of `deploy/`, and the values it recommends.
//! - `POST /ui/database-hosts/check` `{server, values, secrets}` (owners and admins): the proposed settings of a new
//!   host, checked by the agent with the server's hardware: 422 with per-field errors, or the capacity plan.
//! - `POST /ui/database-hosts` `{server, values, secrets, password}` (owners and admins, password): enrolls the
//!   server. 202 with the task.
//! - `POST /ui/database-hosts/recover/runs` `{server, values, secrets}` (owners and admins): the backups in S3 that a
//!   recovery onto a checked server can start from. The S3 secret and the backup key go to the agent with this read
//!   and are not kept.
//! - `POST /ui/database-hosts/recover` `{server, values, secrets, run, password}` (owners and admins, password):
//!   recovers a lost host onto a new server from its backups in S3. The backup key reaches the host once, in the
//!   task, and coolify-rs keeps no copy. 202 with the task.
//! - `POST /ui/database-hosts/{server}/agent/update` (owners and admins): installs the agent this coolify-rs ships
//!   and runs every component with it. 202 with the task.
//! - `DELETE /ui/database-hosts/{server}` `{password, confirm, stop_timers, remove_agent}` (owners and admins,
//!   password, the server's name typed): coolify-rs stops managing the host. Its databases keep running; the timers
//!   and the agent stay unless they are asked to go. 202 with the task.
//!   With `forget`, coolify-rs forgets the host without reaching the server, for a server that is gone or whose setup
//!   failed: nothing on the server changes. 200.
//! - `GET /ui/database-hosts/{server}/overview`, `/capacity`, `/settings`, `/firewall`: what the agent reads now,
//!   or the last read with its age when the host cannot be reached. Secrets are only "set" or not.
//! - `POST /ui/database-hosts/{server}/settings/check` `{values, remove, secrets}` and `PATCH .../settings`
//!   (owners and admins): checks, then saves the settings page's changes. 202 with the task.
//! - `POST /ui/database-hosts/{server}/modules/{module}` `{apply_now?}` (owners and admins): runs a component again;
//!   with `apply_now`, a change that needs a restart is applied at once instead of in the maintenance window.
//! - `GET /ui/database-hosts/{server}/watchdog`: the health checks: the open problems, when the checks ran last, and
//!   whether the maintenance window runs. Kept like the other reads.
//! - `POST /ui/database-hosts/{server}/alerts/test` (owners and admins): a test message to the alert receiver. 202
//!   with the task.
//! - `GET /ui/database-hosts/{server}/firewall/servers` (owners and admins): the team's other servers and their
//!   addresses, to allow them.
//! - `POST` and `DELETE /ui/database-hosts/{server}/firewall/rules` `{port, sources}` (owners and admins): opens a
//!   port to some addresses, or closes it. 202 with the task.
//! - The Databases page: `databases`, `projects` and their checks, a Redis's access and memory, and a project's
//!   delete, in [`databases`].
//! - The Backups page: the backups, the restorable period, one backup's parts, and the backup actions, in
//!   [`backups`].
//! - The Restore page, and a database's export and import, in [`restore`].

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use coolify_db::servers::ServerRow;
use coolify_dbhost::config::{Module, Placement};
use coolify_dbhost::protocol::{Action, AgentError, ErrorCode, Request, Secrets};
use coolify_dbhost::settings::{Mode, shape};
use coolify_dbhost_control::agent::CallError;
use coolify_dbhost_control::eligibility::{self, Reason};
use coolify_dbhost_control::records::{self, Actor, Host, host_state};
use coolify_dbhost_control::service::{OVERVIEW, Task, new_id};
use coolify_dbhost_control::{DbHosts, StartError};
use serde::Deserialize;
use serde_json::{Map, Value, json};

mod backups;
mod databases;
mod restore;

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
        .route("/ui/database-hosts/{server}/jobs/{id}/log", get(job_log))
        .route("/ui/database-hosts/{server}/ca.pem", get(ca))
        .route("/ui/database-hosts/form", get(form))
        .route("/ui/database-hosts/setup", get(setup))
        .route("/ui/database-hosts/check", post(enroll_check))
        .route("/ui/database-hosts", post(enroll))
        .route("/ui/database-hosts/recover/runs", post(recover_runs))
        .route("/ui/database-hosts/recover", post(recover))
        .route("/ui/database-hosts/{server}", axum::routing::delete(remove))
        .route(
            "/ui/database-hosts/{server}/agent/update",
            post(agent_update),
        )
        .route("/ui/database-hosts/{server}/overview", get(overview))
        .route("/ui/database-hosts/{server}/capacity", get(capacity))
        .route(
            "/ui/database-hosts/{server}/settings",
            get(settings).patch(settings_save),
        )
        .route(
            "/ui/database-hosts/{server}/settings/check",
            post(settings_check),
        )
        .route("/ui/database-hosts/{server}/modules/{module}", post(module))
        .route("/ui/database-hosts/{server}/watchdog", get(watchdog))
        .route("/ui/database-hosts/{server}/alerts/test", post(alert_test))
        .route("/ui/database-hosts/{server}/firewall", get(firewall))
        .route(
            "/ui/database-hosts/{server}/firewall/servers",
            get(firewall_servers),
        )
        .route(
            "/ui/database-hosts/{server}/firewall/rules",
            post(firewall_allow).delete(firewall_deny),
        )
        .route(
            "/ui/database-hosts/{server}/databases",
            get(databases::list),
        )
        .route(
            "/ui/database-hosts/{server}/databases/{project}/{engine}",
            get(databases::show).delete(databases::delete),
        )
        .route(
            "/ui/database-hosts/{server}/databases/{project}/{engine}/test",
            post(databases::test),
        )
        .route(
            "/ui/database-hosts/{server}/databases/{project}/{engine}/password",
            post(databases::password),
        )
        .route(
            "/ui/database-hosts/{server}/databases/{project}/redis/allow",
            post(databases::redis_allow),
        )
        .route(
            "/ui/database-hosts/{server}/databases/{project}/redis/deny",
            post(databases::redis_deny),
        )
        .route(
            "/ui/database-hosts/{server}/databases/{project}/redis/memory",
            patch(databases::redis_memory),
        )
        .route(
            "/ui/database-hosts/{server}/projects/check",
            post(databases::check),
        )
        .route(
            "/ui/database-hosts/{server}/projects",
            post(databases::create),
        )
        .route("/ui/database-hosts/{server}/backups", get(backups::list))
        .route(
            "/ui/database-hosts/{server}/backups/pitr",
            get(backups::pitr),
        )
        .route(
            "/ui/database-hosts/{server}/backups/run",
            post(backups::run),
        )
        .route(
            "/ui/database-hosts/{server}/backups/verify",
            post(backups::verify),
        )
        .route(
            "/ui/database-hosts/{server}/backups/sync",
            post(backups::sync),
        )
        .route(
            "/ui/database-hosts/{server}/backups/free-space",
            post(backups::free_space),
        )
        .route(
            "/ui/database-hosts/{server}/backups/unpause",
            post(backups::unpause),
        )
        .route(
            "/ui/database-hosts/{server}/backups/key-saved",
            post(backups::key_saved),
        )
        .route(
            "/ui/database-hosts/{server}/backups/{run}",
            get(backups::show),
        )
        .route(
            "/ui/database-hosts/{server}/restores/check",
            post(restore::check),
        )
        .route("/ui/database-hosts/{server}/restores", post(restore::start))
        .route(
            "/ui/database-hosts/{server}/databases/{project}/{engine}/export",
            post(restore::export),
        )
        .route(
            "/ui/database-hosts/{server}/exports/{file}",
            get(restore::download),
        )
        .route(
            "/ui/database-hosts/{server}/imports/uploads",
            post(restore::upload),
        )
        .route(
            "/ui/database-hosts/{server}/databases/{project}/{engine}/import",
            post(restore::import),
        )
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

/// The placement a server gets as a database host (ADR 0021): the server coolify-rs runs on is shared, every other
/// server dedicated. It is never stored: the server says it.
fn placement_of(row: &ServerRow) -> Placement {
    Placement::of_server(crate::place_resource::is_localhost(row))
}

fn reasons_json(reasons: &[Reason]) -> Value {
    reasons
        .iter()
        .map(|r| json!({ "code": r, "message": r.message() }))
        .collect()
}

async fn nav(State(state): State<AppState>, Extension(ctx): Extension<AuthCtx>) -> ApiResult {
    let db = hosts(&state)?.db();
    let mut servers = Vec::new();
    for host in records::hosts(db, ctx.team_id).await.map_err(internal)? {
        if let Some(row) = coolify_db::servers::find_by_id(&state.db, host.server_id).await? {
            servers.push(row.uuid);
        }
    }
    Ok(
        ok(json!({ "enabled": true, "admin": ctx.is_team_admin(), "servers": servers }))
            .into_response(),
    )
}

async fn list(State(state): State<AppState>, Extension(ctx): Extension<AuthCtx>) -> ApiResult {
    let dbhosts = hosts(&state)?;
    let mut out = Vec::new();
    for host in records::hosts(dbhosts.db(), ctx.team_id)
        .await
        .map_err(internal)?
    {
        let host = dbhosts.check_agent(host).await.map_err(internal)?;
        let Some(row) = coolify_db::servers::find_by_id(&state.db, host.server_id).await? else {
            continue;
        };
        let mut v = serde_json::to_value(&host).map_err(internal)?;
        v["server"] = json!({
            "uuid": row.uuid,
            "name": text(&row, "name"),
            "ip": text(&row, "ip"),
        });
        let last = records::observation(dbhosts.db(), host.server_id, OVERVIEW)
            .await
            .map_err(internal)?;
        v["summary"] = summary(&host, last.as_ref());
        out.push(v);
    }
    Ok(ok(json!({ "hosts": out, "admin": ctx.is_team_admin() })).into_response())
}

/// A reading of the list older than this is stale: three of the poller's minutes.
const SUMMARY_STALE_AFTER: chrono::TimeDelta = chrono::TimeDelta::minutes(3);

/// What the list of hosts shows of a host's last overview, which the poller keeps at most a minute old: the engines
/// and their versions, the open problems of the health checks, the last backup and the next maintenance window.
/// Before any overview, only the engines the host was set up with.
///
/// `live` is `null` before any read, `false` when the last read failed (the figures are older), and `true` when it
/// worked. `stale` says a reading that worked is old all the same: the poller reads only Ready and Degraded hosts, so
/// a host in another state keeps the reading it had, and a poller that stopped leaves the last one.
fn summary(host: &Host, last: Option<&records::Observation>) -> Value {
    let overview = last.and_then(|o| o.payload.as_ref());
    let engines: Vec<Value> = match overview.and_then(|o| o["engines"].as_array()) {
        Some(list) => list
            .iter()
            .filter_map(|e| {
                let engine = e["engine"].as_str()?;
                Some(json!({
                    "engine": engine,
                    "version": e["version"].as_str(),
                    "health": e["health"].as_str(),
                    "instances": e["instances"].as_u64(),
                }))
            })
            .collect(),
        None => host
            .engines
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(_, on)| on.as_bool() == Some(true))
                    .map(|(engine, _)| json!({ "engine": engine, "version": null, "health": null }))
                    .collect()
            })
            .unwrap_or_default(),
    };
    let int = |v: &Value| v.as_i64().filter(|n| *n > 0);
    let live = last.map(|o| o.payload.is_some() && o.error.is_none());
    let polled =
        [records::host_state::READY, records::host_state::DEGRADED].contains(&host.state.as_str());
    let stale = live == Some(true)
        && last
            .is_some_and(|o| !polled || chrono::Utc::now() - o.observed_at > SUMMARY_STALE_AFTER);
    json!({
        "observed_at": last.filter(|o| o.payload.is_some()).map(|o| o.observed_at),
        "live": live,
        "stale": stale,
        "engines": engines,
        "problems": overview.and_then(|o| o["monitoring"]["open"].as_u64()),
        "backups": overview.map(|o| json!({
            "on": o["backups"]["local"] == true || o["backups"]["s3"] == true,
            "last": int(&o["backups"]["last"]),
        })),
        "next_window": overview.and_then(|o| int(&o["monitoring"]["next_window"])),
    })
}

async fn eligible(State(state): State<AppState>, Extension(ctx): Extension<AuthCtx>) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let enrolled = crate::database_hosts::enrolled(&state).await?;
    let mut out = Vec::new();
    for row in coolify_db::servers::list_by_name(&state.db, ctx.team_id).await? {
        let reasons = reasons_for(&state, dbhosts, &row, &enrolled).await?;
        out.push(json!({
            "uuid": row.uuid,
            "name": text(&row, "name"),
            "ip": text(&row, "ip"),
            "placement": placement_of(&row),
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
    let reasons = reasons_for(&state, dbhosts, &row, &enrolled).await?;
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
        Err(e) => Err(start_error(e)),
    }
}

fn start_error(e: StartError) -> ApiError {
    match e {
        StartError::Busy => message(StatusCode::CONFLICT, StartError::Busy.to_string()),
        StartError::Conflict(m) => message(StatusCode::CONFLICT, m),
        StartError::Unavailable(reason) => message(StatusCode::SERVICE_UNAVAILABLE, reason),
        StartError::Db(e) => internal(e),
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
    let host = match records::host_for_server(db, row.id)
        .await
        .map_err(internal)?
    {
        Some(host) => Some(hosts(&state)?.check_agent(host).await.map_err(internal)?),
        None => None,
    };
    let enrolled = crate::database_hosts::enrolled(&state).await?;
    let reasons =
        eligibility::reasons(&crate::database_hosts::candidate(&state, &row, &enrolled).await?);
    Ok(ok(json!({
        "host": host,
        "placement": placement_of(&row),
        "eligible": reasons.is_empty(),
        "reasons": reasons_json(&reasons),
        "admin": ctx.is_team_admin(),
    }))
    .into_response())
}

#[derive(Deserialize)]
struct JobsQuery {
    #[serde(default)]
    page: Option<i64>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    action: Option<String>,
}

impl JobsQuery {
    /// The Activity page's filter; 422 for a state or a task kind that does not exist.
    fn filter(&self) -> Result<records::Filter, ApiError> {
        use coolify_dbhost::jobs::JobState;
        let states = match self.state.as_deref().filter(|s| !s.is_empty()) {
            None => Vec::new(),
            Some("active") => vec![JobState::Queued, JobState::Waiting, JobState::Running],
            Some("succeeded") => vec![JobState::Succeeded],
            Some("failed") => vec![JobState::Failed],
            Some(_) => {
                return Err(invalid(&[(
                    Some("state".into()),
                    "The state must be active, succeeded or failed.".into(),
                )]));
            }
        };
        let action = match self.action.as_deref().filter(|a| !a.is_empty()) {
            None => None,
            Some(a) if Action::ALL.iter().any(|known| known.as_str() == a) => Some(a.to_owned()),
            Some(_) => {
                return Err(invalid(&[(
                    Some("action".into()),
                    "There is no such kind of task.".into(),
                )]));
            }
        };
        Ok(records::Filter { states, action })
    }
}

/// Who started each task: the user's name, or their email when they have none. A task coolify-rs started on its own
/// has none; one whose user is gone reads "A removed user".
async fn started_by(state: &AppState, jobs: &[records::Job]) -> Result<Vec<Value>, ApiError> {
    let mut names: std::collections::HashMap<i64, Option<String>> =
        std::collections::HashMap::new();
    let mut out = Vec::with_capacity(jobs.len());
    for job in jobs {
        let by = match job.user_id {
            None => None,
            Some(id) => {
                let name = match names.entry(id) {
                    std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let name = coolify_db::users::get(&state.db, id).await?.map(|u| {
                            if u.name.trim().is_empty() {
                                u.email
                            } else {
                                u.name
                            }
                        });
                        e.insert(name).clone()
                    }
                };
                // A member who has since left the instance still started the task.
                Some(name.unwrap_or_else(|| "A removed user".to_owned()))
            }
        };
        let mut v = serde_json::to_value(job).map_err(internal)?;
        v["by"] = json!(by);
        out.push(v);
    }
    Ok(out)
}

async fn jobs(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    Query(q): Query<JobsQuery>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    let row = server(&state, &ctx, &uuid).await?;
    let page = q.page.unwrap_or(1).max(1);
    let filter = q.filter()?;
    let (list, total) = records::list_filtered(dbhosts.db(), row.id, &filter, page, PER_PAGE)
        .await
        .map_err(internal)?;
    for job in &list {
        dbhosts.ensure_following(job);
    }
    let actions = records::actions(dbhosts.db(), row.id)
        .await
        .map_err(internal)?;
    Ok(ok(json!({
        "jobs": started_by(&state, &list).await?,
        "total": total,
        "page": page,
        "per_page": PER_PAGE,
        "actions": actions,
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

/// The most a log download holds: more than coolify-rs keeps of one task (`LogLimits`) with the time, level and
/// component of every line, so it cuts only a log that was stored before those limits existed.
const MAX_LOG_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;
/// Lines read from the database for one piece of a log download.
const LOG_DOWNLOAD_PAGE: i64 = 2000;
/// The last line of a download cut at [`MAX_LOG_DOWNLOAD_BYTES`].
const LOG_DOWNLOAD_CUT: &str = "[the log is cut here: it is longer than a download holds]\n";

/// A task's log as the body of a download, read and sent a page at a time, so its size never sits in memory. A
/// database error ends the body with an error, so the browser does not keep a file that is cut short.
fn log_body(db: coolify_db::Db, id: String) -> axum::body::Body {
    axum::body::Body::from_stream(futures_util::stream::unfold(
        Some((db, id, 0i32, 0usize)),
        |next| async move {
            let (db, id, after, sent) = next?;
            let lines = match records::lines(&db, &id, after, LOG_DOWNLOAD_PAGE).await {
                Ok(lines) => lines,
                Err(e) => return Some((Err(std::io::Error::other(e)), None)),
            };
            let last = lines.last()?.seq;
            let mut text = String::new();
            for l in &lines {
                text.push_str(&format!(
                    "{}  {:<5}  {}  {}\n",
                    l.ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    l.level.as_str(),
                    l.component,
                    l.msg
                ));
                if sent.saturating_add(text.len()) >= MAX_LOG_DOWNLOAD_BYTES {
                    text.push_str(LOG_DOWNLOAD_CUT);
                    return Some((Ok(axum::body::Bytes::from(text)), None));
                }
            }
            let sent = sent.saturating_add(text.len());
            Some((
                Ok(axum::body::Bytes::from(text)),
                Some((db, id, last, sent)),
            ))
        },
    ))
}

/// A task's whole log as a text file: one line per entry, with its time, level and component. The lines were redacted
/// on the host before coolify-rs copied them, so every member may read them, as on the Activity page.
async fn job_log(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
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
    let file = format!("coolify-dbhost-{}-{}.log", job.action, &job.id[..8]);
    let mut response = Response::builder()
        .header(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{file}\""),
        )
        .body(log_body(dbhosts.db().clone(), job.id.clone()))
        .map_err(|_| ApiError::Internal)?;
    response.headers_mut().insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// The largest CA certificate coolify-rs passes on; an RSA 4096 certificate is about 2 KiB.
const MAX_CA_BYTES: usize = 64 * 1024;

/// The certificate of the host's CA as a file: public material that clients verify the database servers with, so
/// every member may download it. The host is untrusted input: only a certificate in PEM is passed on.
async fn ca(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> Result<Response, ApiError> {
    let dbhosts = hosts(&state)?;
    let row = server(&state, &ctx, &uuid).await?;
    let host = host_of(dbhosts, &row).await?;
    set_up(&host)?;
    let answer = dbhosts
        .read(row.id, &Request::new(new_id(), Action::Ca))
        .await
        .map_err(call_error)?;
    let pem = answer["pem"]
        .as_str()
        .filter(|p| {
            p.len() <= MAX_CA_BYTES
                && p.trim_start().starts_with("-----BEGIN CERTIFICATE-----")
                && p.trim_end().ends_with("-----END CERTIFICATE-----")
                && p.bytes()
                    .all(|b| b == b'\n' || b == b'\r' || (0x20..0x7f).contains(&b))
        })
        .ok_or_else(|| {
            message(
                StatusCode::BAD_GATEWAY,
                "The server's answer is not a certificate.",
            )
        })?;
    let mut response = Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/x-pem-file")
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            "attachment; filename=\"coolify-dbhost-ca.pem\"",
        )
        .body(axum::body::Body::from(pem.to_owned()))
        .map_err(|_| ApiError::Internal)?;
    response.headers_mut().insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

fn actor(ctx: &AuthCtx, meta: Meta) -> Actor {
    Actor {
        team_id: ctx.team_id,
        user_id: Some(ctx.user_id),
        ip: meta.ip,
        user_agent: meta.user_agent,
    }
}

/// 422 with the agent's or coolify-rs's problems by field, in the shape the forms read. A problem about the
/// settings as a whole is under `settings`.
fn invalid(problems: &[(Option<String>, String)]) -> ApiError {
    let mut errors = Map::new();
    for (key, msg) in problems {
        let key = key.clone().unwrap_or_else(|| "settings".to_owned());
        match errors.get_mut(&key).and_then(Value::as_array_mut) {
            Some(list) => list.push(Value::String(msg.clone())),
            None => {
                errors.insert(key, json!([msg]));
            }
        }
    }
    let first = problems
        .first()
        .map_or("The settings are not valid.", |(_, m)| m.as_str());
    ApiError::Status(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({ "message": first, "errors": errors }),
    )
}

fn agent_error(e: AgentError) -> ApiError {
    let status = match e.code {
        ErrorCode::Invalid => {
            return invalid(&[(e.field, e.message)]);
        }
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Conflict | ErrorCode::Refused | ErrorCode::Busy | ErrorCode::AgentMismatch => {
            StatusCode::CONFLICT
        }
        ErrorCode::Failed => StatusCode::BAD_GATEWAY,
    };
    message(status, e.message)
}

/// A read that did not reach the agent answers 502 with what SSH said.
fn call_error(e: CallError) -> ApiError {
    match e {
        CallError::Transport(m) => message(StatusCode::BAD_GATEWAY, m),
        CallError::Agent(e) => agent_error(e),
    }
}

/// The server's database host; 404 when it has none.
async fn host_of(dbhosts: &DbHosts, row: &ServerRow) -> Result<Host, ApiError> {
    let host = records::host_for_server(dbhosts.db(), row.id)
        .await
        .map_err(internal)?
        .ok_or_else(|| message(StatusCode::NOT_FOUND, "This server is not a database host."))?;
    dbhosts.check_agent(host).await.map_err(internal)
}

/// A host that is set up: changes wait until enrollment or a recovery succeeded, and while the agent is outdated,
/// updated or the host is removed.
fn set_up(host: &Host) -> Result<(), ApiError> {
    let why = match host.state.as_str() {
        host_state::READY | host_state::DEGRADED => return Ok(()),
        host_state::AGENT_MISMATCH => coolify_dbhost_control::service::AGENT_MISMATCH,
        host_state::UPDATING => {
            "The agent is being updated. Try again once the update has finished."
        }
        host_state::REMOVING => "This database host is being removed.",
        host_state::RECOVERING => {
            "This database host is being recovered. Try again once the recovery has finished."
        }
        _ => "This database host is not set up yet. Finish its setup first.",
    };
    Err(message(StatusCode::CONFLICT, why))
}

/// The settings a form sends. Secrets travel apart from the values; an empty secret means "keep".
#[derive(Deserialize)]
struct SettingsInput {
    #[serde(default)]
    server: String,
    #[serde(default)]
    values: Map<String, Value>,
    #[serde(default)]
    remove: Vec<String>,
    #[serde(default)]
    secrets: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    password: Option<String>,
}

impl SettingsInput {
    fn args(&self) -> Map<String, Value> {
        let mut args = Map::new();
        args.insert("values".into(), Value::Object(self.values.clone()));
        if !self.remove.is_empty() {
            args.insert("remove".into(), json!(self.remove));
        }
        args
    }

    fn secrets(&self) -> Secrets {
        let mut out = Secrets::default();
        for (k, v) in &self.secrets {
            if !v.is_empty() {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    /// The settings of a setup of this server: coolify-rs, not the form, names its placement (ADR 0021).
    fn placed(mut self, row: &ServerRow) -> SettingsInput {
        self.values
            .insert("HOST_PLACEMENT".into(), json!(placement_of(row).as_str()));
        self
    }

    /// What the Activity page shows: the values, what is removed, and the names of the secrets.
    fn summary(&self) -> Value {
        let secrets = self.secrets();
        json!({
            "values": self.values,
            "remove": self.remove,
            "secrets": secrets.keys().collect::<Vec<_>>(),
        })
    }
}

/// The shape checks here, then the agent's checks with the server's `host.env`, hardware and connection. On
/// success, the agent's answer: the resolved settings, the components that run, and the capacity plan.
async fn check_with_agent(
    dbhosts: &DbHosts,
    server_id: i64,
    mode: Mode,
    input: &SettingsInput,
) -> Result<Value, ApiError> {
    let args = input.args();
    let secrets = input.secrets();
    let problems = shape(mode, &args, &secrets);
    if !problems.is_empty() {
        let list: Vec<_> = problems.into_iter().map(|p| (p.key, p.message)).collect();
        return Err(invalid(&list));
    }
    let mut request = Request::new(new_id(), Action::SettingsCheck);
    request.args = args;
    request.args.insert(
        "mode".into(),
        json!(if mode == Mode::Enroll {
            "enroll"
        } else {
            "settings"
        }),
    );
    request.secrets = secrets;
    let answer = dbhosts
        .read(server_id, &request)
        .await
        .map_err(call_error)?;
    if answer["ok"] == true {
        return Ok(answer);
    }
    let list: Vec<_> = answer["problems"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| {
                    (
                        p["key"].as_str().map(str::to_owned),
                        p["message"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Err(invalid(&list))
}

/// Why a server cannot become a database host. A host whose setup failed may be set up again, so being one does
/// not count then.
async fn reasons_for(
    state: &AppState,
    dbhosts: &DbHosts,
    row: &ServerRow,
    enrolled: &std::collections::HashSet<i64>,
) -> Result<Vec<Reason>, ApiError> {
    let failed = records::host_for_server(dbhosts.db(), row.id)
        .await
        .map_err(internal)?
        .is_some_and(|h| h.state == host_state::ERROR);
    Ok(
        eligibility::reasons(&crate::database_hosts::candidate(state, row, enrolled).await?)
            .into_iter()
            .filter(|r| !(failed && *r == Reason::Enrolled))
            .collect(),
    )
}

/// The eligibility of a server for enrollment. A host whose enrollment failed may enroll again.
async fn enrollable(state: &AppState, dbhosts: &DbHosts, row: &ServerRow) -> Result<(), ApiError> {
    let host = records::host_for_server(dbhosts.db(), row.id)
        .await
        .map_err(internal)?;
    if host.as_ref().is_some_and(|h| h.state != host_state::ERROR) {
        return Err(message(
            StatusCode::CONFLICT,
            "This server is already a database host.",
        ));
    }
    let enrolled = crate::database_hosts::enrolled(state).await?;
    let reasons = reasons_for(state, dbhosts, row, &enrolled).await?;
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Status(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "message": "This server cannot become a database host.",
                "reasons": reasons_json(&reasons),
            }),
        ))
    }
}

async fn enroll_check(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Json(input): Json<SettingsInput>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &input.server).await?;
    enrollable(&state, dbhosts, &row).await?;
    let input = input.placed(&row);
    let answer = check_with_agent(dbhosts, row.id, Mode::Enroll, &input).await?;
    Ok(ok(answer).into_response())
}

async fn enroll(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: Meta,
    Json(input): Json<SettingsInput>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &input.server).await?;
    if !crate::ui::password_confirmed(&state, ctx.user_id, input.password.as_deref()).await? {
        return Err(invalid(&[(
            Some("password".into()),
            "The provided password is incorrect.".into(),
        )]));
    }
    enrollable(&state, dbhosts, &row).await?;
    let input = input.placed(&row);
    check_with_agent(dbhosts, row.id, Mode::Enroll, &input).await?;
    let mut task = Task::new(Action::Enroll);
    task.args = input.args();
    task.secrets = input.secrets();
    task.summary = input.summary();
    let job = dbhosts
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

/// Answers an observation with the host it belongs to.
async fn observed(
    state: &AppState,
    ctx: &AuthCtx,
    uuid: &str,
    kind: &str,
    action: Action,
) -> ApiResult {
    let dbhosts = hosts(state)?;
    let row = server(state, ctx, uuid).await?;
    let host = host_of(dbhosts, &row).await?;
    let read = dbhosts
        .observe(row.id, kind, &Request::new(new_id(), action))
        .await
        .map_err(call_error)?;
    // The state may have moved with this read.
    let host = records::host_for_server(dbhosts.db(), row.id)
        .await
        .map_err(internal)?
        .unwrap_or(host);
    let mut out = serde_json::to_value(&read).map_err(internal)?;
    out["host"] = serde_json::to_value(&host).map_err(internal)?;
    out["admin"] = json!(ctx.is_team_admin());
    Ok(ok(out).into_response())
}

async fn overview(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    observed(&state, &ctx, &uuid, "overview", Action::Overview).await
}

async fn capacity(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    observed(&state, &ctx, &uuid, "capacity", Action::Capacity).await
}

async fn settings(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    observed(&state, &ctx, &uuid, "settings", Action::Settings).await
}

async fn firewall(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    observed(&state, &ctx, &uuid, "firewall", Action::Firewall).await
}

/// The server and host of a change by an owner or admin.
async fn changeable(
    state: &AppState,
    ctx: &AuthCtx,
    uuid: &str,
) -> Result<(ServerRow, Host), ApiError> {
    let dbhosts = hosts(state)?;
    team_admin(ctx)?;
    let row = server(state, ctx, uuid).await?;
    let host = host_of(dbhosts, &row).await?;
    set_up(&host)?;
    Ok((row, host))
}

async fn settings_check(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    Json(input): Json<SettingsInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let answer = check_with_agent(hosts(&state)?, row.id, Mode::Settings, &input).await?;
    Ok(ok(answer).into_response())
}

async fn settings_save(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
    Json(input): Json<SettingsInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let dbhosts = hosts(&state)?;
    check_with_agent(dbhosts, row.id, Mode::Settings, &input).await?;
    let mut task = Task::new(Action::SettingsSet);
    task.args = input.args();
    task.secrets = input.secrets();
    task.summary = input.summary();
    let job = dbhosts
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

#[derive(Deserialize, Default)]
struct ModuleInput {
    #[serde(default)]
    apply_now: bool,
}

async fn module(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, name)): Path<(String, String)>,
    meta: Meta,
    body: axum::body::Bytes,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let module = Module::parse(&name)
        .ok_or_else(|| message(StatusCode::NOT_FOUND, "There is no such component."))?;
    // No body is a run without Apply Now, as before.
    let input: ModuleInput = if body.iter().all(u8::is_ascii_whitespace) {
        ModuleInput::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| {
            invalid(&[(
                Some("apply_now".into()),
                "apply_now must be true or false.".into(),
            )])
        })?
    };
    let mut task = Task::new(Action::Module);
    task.args.insert("module".into(), json!(module));
    if input.apply_now {
        task.args.insert("apply_now".into(), json!(true));
    }
    task.summary = json!({ "module": module, "apply_now": input.apply_now });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

async fn watchdog(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    observed(&state, &ctx, &uuid, "watchdog", Action::Watchdog).await
}

async fn alert_test(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, Task::new(Action::AlertTest))
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

async fn firewall_servers(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &uuid).await?;
    host_of(dbhosts, &row).await?;
    let enrolled = crate::database_hosts::enrolled(&state).await?;
    let servers: Vec<Value> = coolify_db::servers::list_by_name(&state.db, ctx.team_id)
        .await?
        .iter()
        .filter(|s| !enrolled.contains(&s.id))
        .map(|s| json!({ "uuid": s.uuid, "name": text(s, "name"), "ip": text(s, "ip") }))
        .collect();
    Ok(ok(json!({ "servers": servers })).into_response())
}

#[derive(Deserialize)]
struct RuleInput {
    #[serde(default)]
    port: Value,
    #[serde(default)]
    sources: Vec<String>,
}

impl RuleInput {
    fn port(&self) -> Result<String, ApiError> {
        let port = match &self.port {
            Value::String(s) => s.trim().to_owned(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        coolify_dbhost::firewall::parse_port(&port)
            .map_err(|m| invalid(&[(Some("port".into()), m)]))?;
        Ok(port)
    }
}

async fn firewall_allow(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
    Json(input): Json<RuleInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let port = input.port()?;
    let sources: Vec<&str> = input
        .sources
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    coolify_dbhost::firewall::CustomRules::default()
        .allow(&port, &sources)
        .map_err(|m| invalid(&[(Some("sources".into()), m)]))?;
    let mut task = Task::new(Action::FirewallAllow);
    task.args.insert("port".into(), json!(port));
    task.args.insert("sources".into(), json!(sources));
    task.summary = json!({ "port": port, "sources": sources });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

async fn firewall_deny(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
    Json(input): Json<RuleInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let port = input.port()?;
    let mut task = Task::new(Action::FirewallDeny);
    task.args.insert("port".into(), json!(port));
    task.summary = json!({ "port": port });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

/// What the Recover page sends: the S3 settings, the S3 secret and the backup key, and the backup to start from.
#[derive(Deserialize)]
struct RecoverInput {
    #[serde(default)]
    server: String,
    /// Set by coolify-rs from the server, never from the request (ADR 0021).
    #[serde(skip)]
    placement: Option<Placement>,
    #[serde(default)]
    values: Map<String, Value>,
    #[serde(default)]
    secrets: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

impl RecoverInput {
    fn args(&self) -> Map<String, Value> {
        let mut args = Map::new();
        args.insert("values".into(), Value::Object(self.values.clone()));
        args.insert("from".into(), json!("s3"));
        if let Some(placement) = self.placement {
            args.insert("placement".into(), json!(placement.as_str()));
        }
        if let Some(run) = self.run.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
            args.insert("run".into(), json!(run));
        }
        args
    }

    fn secrets(&self) -> Secrets {
        let mut out = Secrets::default();
        for (k, v) in &self.secrets {
            if !v.trim().is_empty() {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    /// What the Activity page shows: the S3 settings, the backup, and the names of the secrets.
    fn summary(&self) -> Value {
        let secrets = self.secrets();
        json!({
            "values": self.values,
            "run": self.run,
            "secrets": secrets.keys().collect::<Vec<_>>(),
        })
    }

    /// The recovery onto this server, in its placement.
    fn placed(mut self, row: &ServerRow) -> RecoverInput {
        self.placement = Some(placement_of(row));
        self
    }

    fn request(&self, action: Action) -> Request {
        let mut request = Request::new(new_id(), action);
        request.args = self.args();
        request.secrets = self.secrets();
        request
    }
}

async fn recover_runs(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Json(input): Json<RecoverInput>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &input.server).await?;
    enrollable(&state, dbhosts, &row).await?;
    let input = input.placed(&row);
    let answer = dbhosts
        .read(row.id, &input.request(Action::RecoverRuns))
        .await
        .map_err(call_error)?;
    Ok(ok(answer).into_response())
}

async fn recover(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: Meta,
    Json(input): Json<RecoverInput>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &input.server).await?;
    if !crate::ui::password_confirmed(&state, ctx.user_id, input.password.as_deref()).await? {
        return Err(invalid(&[(
            Some("password".into()),
            "The provided password is incorrect.".into(),
        )]));
    }
    enrollable(&state, dbhosts, &row).await?;
    let input = input.placed(&row);
    let mut task = Task::new(Action::Recover);
    let request = input.request(Action::Recover);
    task.args = request.args;
    task.secrets = request.secrets;
    task.summary = input.summary();
    let job = dbhosts
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

async fn agent_update(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &uuid).await?;
    let host = host_of(dbhosts, &row).await?;
    if ![
        host_state::READY,
        host_state::DEGRADED,
        host_state::AGENT_MISMATCH,
    ]
    .contains(&host.state.as_str())
    {
        set_up(&host)?;
    }
    let job = dbhosts
        .start(&actor(&ctx, meta), row.id, Task::new(Action::AgentUpdate))
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

#[derive(Deserialize)]
struct RemoveInput {
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    confirm: Option<String>,
    #[serde(default)]
    stop_timers: bool,
    #[serde(default)]
    remove_agent: bool,
    /// Without the server: coolify-rs forgets the host and changes nothing on it.
    #[serde(default)]
    forget: bool,
}

async fn remove(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
    Json(input): Json<RemoveInput>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &uuid).await?;
    let host = host_of(dbhosts, &row).await?;
    if !crate::ui::password_confirmed(&state, ctx.user_id, input.password.as_deref()).await? {
        return Err(invalid(&[(
            Some("password".into()),
            "The provided password is incorrect.".into(),
        )]));
    }
    let name = text(&row, "name");
    let name = name.as_str().unwrap_or_default();
    if name.is_empty() || input.confirm.as_deref() != Some(name) {
        return Err(invalid(&[(
            Some("confirm".into()),
            "Type the server's name to confirm.".into(),
        )]));
    }
    if input.forget {
        if input.stop_timers || input.remove_agent {
            return Err(invalid(&[(
                Some("forget".into()),
                "Without the server, nothing on it changes: its timers and its agent stay.".into(),
            )]));
        }
        dbhosts
            .forget(&actor(&ctx, meta), row.id)
            .await
            .map_err(start_error)?;
        return Ok(ok(json!({ "forgotten": true })).into_response());
    }
    if input.remove_agent && !input.stop_timers {
        return Err(invalid(&[(
            Some("stop_timers".into()),
            "The timers run the agent: removing the agent stops them too.".into(),
        )]));
    }
    if ![
        host_state::READY,
        host_state::DEGRADED,
        host_state::AGENT_MISMATCH,
    ]
    .contains(&host.state.as_str())
    {
        set_up(&host)?;
    }
    let mut task = Task::new(Action::Remove);
    task.args
        .insert("stop_timers".into(), json!(input.stop_timers));
    task.args
        .insert("remove_agent".into(), json!(input.remove_agent));
    task.summary = json!({ "stop_timers": input.stop_timers, "remove_agent": input.remove_agent });
    let job = dbhosts
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

/// The settings form of a server's database host: a dedicated host's, or a shared host's on the server coolify-rs
/// runs on (ADR 0021). Without a server, a dedicated host's.
async fn form(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Query(q): Query<ServerQuery>,
) -> ApiResult {
    hosts(&state)?;
    let placement = if q.server.is_empty() {
        Placement::Dedicated
    } else {
        placement_of(&server(&state, &ctx, &q.server).await?)
    };
    let groups: Vec<Value> = coolify_dbhost::form::Group::ALL
        .iter()
        .map(|g| json!({ "id": g, "title": g.title(), "description": g.description() }))
        .collect();
    Ok(ok(json!({
        "placement": placement,
        "groups": groups,
        "fields": coolify_dbhost::form::fields(placement),
    }))
    .into_response())
}

#[derive(Deserialize)]
struct ServerQuery {
    #[serde(default)]
    server: String,
}

async fn setup(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Query(q): Query<ServerQuery>,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &q.server).await?;
    enrollable(&state, dbhosts, &row).await?;
    let info = dbhosts
        .read(row.id, &Request::new(new_id(), Action::AgentInfo))
        .await
        .map_err(call_error)?;
    let current = dbhosts
        .read(row.id, &Request::new(new_id(), Action::Settings))
        .await
        .map_err(call_error)?;
    // A host removed from coolify-rs is still one on the server: it is not set up again.
    if current["enrolled"] == true {
        return Err(message(
            StatusCode::CONFLICT,
            "This server is already a database host. A host removed from coolify-rs is not added again: recover its \
             backups onto a new server instead.",
        ));
    }
    let facts: coolify_dbhost::config::HostFacts =
        serde_json::from_value(current["facts"].clone()).map_err(internal)?;
    let available: Vec<Module> =
        serde_json::from_value(current["available"].clone()).unwrap_or_default();
    let profile = coolify_dbhost::profiles::matching(&facts);
    let placement = placement_of(&row);
    let values: Map<String, Value> = coolify_dbhost::profiles::starting_values(profile, &available)
        .into_iter()
        .filter(|(k, _)| placement.offers(k))
        .map(|(k, v)| (k.to_owned(), Value::String(v.to_owned())))
        .collect();
    Ok(ok(json!({
        "placement": placement,
        "facts": facts,
        "available": available,
        "client": info.get("client").cloned().unwrap_or(Value::Null),
        "profile": profile.map(|p| json!({ "id": p.id, "name": p.name })),
        "values": values,
    }))
    .into_response())
}
