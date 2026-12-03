//! The Databases page of a database host: its projects, their databases and accounts.
//!
//! - `GET /ui/database-hosts/{server}/databases?all=`: one row per project and engine, the state of each engine,
//!   and with `all=1` every database on the host. The last read answers with its age when the host cannot be
//!   reached.
//! - `GET /ui/database-hosts/{server}/databases/{project}/{engine}` (owners and admins): the connection details.
//!   They hold the password, so coolify-rs reads them from the server each time, never keeps them, answers
//!   `Cache-Control: no-store`, and records in the audit log that they were viewed.
//! - `POST /ui/database-hosts/{server}/projects/check` `{name, engines, prefix, extensions, connections, memory_mb,
//!   cache}` (owners and admins): the checks of a new project as you type: 422 with per-field errors, or the names
//!   and settings that result.
//! - `POST /ui/database-hosts/{server}/projects` with the same body (owners and admins): creates the project. 202
//!   with the task.
//! - `POST /ui/database-hosts/{server}/databases/{project}/{engine}/test` (owners and admins): the self-test of the
//!   project's account. 202 with the task.
//! - `POST /ui/database-hosts/{server}/databases/{project}/{engine}/password` `{confirm}` (owners and admins): a new
//!   password, set at once; `confirm` is the project's name. 202 with the task.
//! - `DELETE /ui/database-hosts/{server}/databases/{project}/{engine}` `{confirm, password, drop}` (owners and
//!   admins, password): removes the project's account on the engine. MySQL keeps the databases unless `drop`;
//!   PostgreSQL and Redis always go with their data. Whatever goes is first kept in a safety copy. 202 with the task.
//! - `POST /ui/database-hosts/{server}/databases/{project}/redis/allow` `{sources, port?}` (owners and admins): the
//!   project's Redis, reachable from these addresses with TLS, on the first free port from `REDIS_PUBLIC_PORT_BASE`
//!   unless one is given. 202 with the task.
//! - `POST /ui/database-hosts/{server}/databases/{project}/redis/deny` (owners and admins): reachable on the server
//!   only again. 202 with the task.
//! - `PATCH /ui/database-hosts/{server}/databases/{project}/redis/memory` `{memory_mb}` (owners and admins): a new
//!   memory limit; a durable Redis needs its data to fit in 60% of it. 202 with the task.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use coolify_dbhost::config::valid_project_name;
use coolify_dbhost::projects::{Engine, Options, propose};
use coolify_dbhost::protocol::{Action, Request};
use coolify_dbhost_control::records;
use coolify_dbhost_control::service::{Task, new_id};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    accepted, actor, call_error, changeable, host_of, hosts, internal, invalid, message, server,
    start_error, team_admin,
};
use crate::audit::Meta;
use crate::auth::AuthCtx;
use crate::response::{ApiError, ApiResult, ok};
use crate::state::AppState;

#[derive(Deserialize)]
pub(super) struct ListQuery {
    #[serde(default)]
    all: Option<String>,
}

pub(super) async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    Query(q): Query<ListQuery>,
) -> ApiResult {
    let all = matches!(q.all.as_deref(), Some("1" | "true"));
    let dbhosts = hosts(&state)?;
    let row = server(&state, &ctx, &uuid).await?;
    let host = host_of(dbhosts, &row).await?;
    let mut request = Request::new(new_id(), Action::Databases);
    if all {
        request.args.insert("all".into(), json!(true));
    }
    let kind = if all { "databases_all" } else { "databases" };
    let mut read = dbhosts
        .observe(row.id, kind, &request)
        .await
        .map_err(call_error)?;
    known_engines(&mut read.data);
    let host = records::host_for_server(dbhosts.db(), row.id)
        .await
        .map_err(internal)?
        .unwrap_or(host);
    let mut out = serde_json::to_value(&read).map_err(internal)?;
    out["host"] = serde_json::to_value(&host).map_err(internal)?;
    out["admin"] = json!(ctx.is_team_admin());
    Ok(ok(out).into_response())
}

/// The host's answer is untrusted: a row whose engine is not one coolify-rs knows is left out, so no other text reaches
/// the page where the name of an engine goes.
fn known_engines(data: &mut Value) {
    for key in ["rows", "engines", "all"] {
        if let Some(list) = data.get_mut(key).and_then(Value::as_array_mut) {
            list.retain(|row| {
                row.get("engine")
                    .and_then(Value::as_str)
                    .and_then(Engine::parse)
                    .is_some()
            });
        }
    }
}

/// The project and engine of a path, checked here before the agent checks them again.
pub(super) fn project_path(project: &str, engine: &str) -> Result<Engine, ApiError> {
    let engine = Engine::parse(engine);
    match engine {
        Some(e) if valid_project_name(project) => Ok(e),
        _ => Err(message(
            StatusCode::NOT_FOUND,
            "This project has no database on that engine.",
        )),
    }
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) async fn show(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project, engine)): Path<(String, String, String)>,
    meta: Meta,
) -> ApiResult {
    let dbhosts = hosts(&state)?;
    team_admin(&ctx)?;
    let row = server(&state, &ctx, &uuid).await?;
    host_of(dbhosts, &row).await?;
    let engine = project_path(&project, &engine)?;
    let request = Request::new(new_id(), Action::DatabaseShow)
        .arg("project", project.as_str())
        .arg("engine", engine.as_str());
    let answer = dbhosts.read(row.id, &request).await;
    let target = format!("{project}/{}", engine.as_str());
    let outcome = if answer.is_ok() { "ok" } else { "failed" };
    records::audit(
        dbhosts.db(),
        &actor(&ctx, meta),
        row.id,
        "database_show",
        &target,
        outcome,
    )
    .await
    .map_err(internal)?;
    let data = answer.map_err(call_error)?;
    Ok(no_store(ok(data).into_response()))
}

/// A new project as the form sends it.
#[derive(Deserialize)]
pub(super) struct ProjectInput {
    #[serde(default)]
    name: String,
    #[serde(default)]
    engines: Vec<String>,
    #[serde(default)]
    prefix: String,
    /// PostgreSQL: extensions from the list of eleven.
    #[serde(default)]
    extensions: Vec<String>,
    /// PostgreSQL: the role's connection limit; none for the server's.
    #[serde(default)]
    connections: Option<u32>,
    /// Redis: the memory limit; none for the host's default.
    #[serde(default)]
    memory_mb: Option<u32>,
    /// Redis: a cache, whose keys give way and which keeps nothing on disk.
    #[serde(default)]
    cache: bool,
}

/// A number of what the host read, if it is one.
fn observed_number(observed: &Value, key: &str) -> Option<u32> {
    observed[key].as_u64().and_then(|n| u32::try_from(n).ok())
}

impl ProjectInput {
    /// The checks of `create`, with the engines the host has and the projects it holds.
    fn check(&self, observed: &Value) -> Result<coolify_dbhost::projects::Proposal, ApiError> {
        let mut problems: Vec<(Option<String>, String)> = Vec::new();
        let mut engines = Vec::new();
        for e in &self.engines {
            match Engine::parse(e) {
                Some(e) => engines.push(e),
                None => problems.push((Some("engines".into()), format!("{e} is not an engine."))),
            }
        }
        if !problems.is_empty() {
            return Err(invalid(&problems));
        }
        let available: Vec<Engine> = observed["available"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .filter_map(Engine::parse)
                    .collect()
            })
            .unwrap_or_default();
        let name = self.name.trim();
        let options = Options {
            prefix: self.prefix.trim().to_owned(),
            extensions: self.extensions.clone(),
            connections: self.connections,
            memory_mb: self.memory_mb,
            cache: self.cache,
        };
        // The host's default limit; only a new Redis without a limit of its own uses it.
        let default_memory = match observed_number(observed, "redis_memory_mb") {
            Some(mb) => mb,
            None if engines.contains(&Engine::Redis) && self.memory_mb.is_none() => {
                return Err(invalid(&[(
                    Some("memory_mb".into()),
                    "Give the memory limit in MB.".into(),
                )]));
            }
            None => self.memory_mb.unwrap_or(0),
        };
        let proposal =
            propose(name, &engines, &options, &available, default_memory).map_err(|ps| {
                invalid(
                    &ps.into_iter()
                        .map(|p| (Some(p.field.to_owned()), p.message))
                        .collect::<Vec<_>>(),
                )
            })?;
        // A role may not hold more connections than the server takes.
        if let (Some(n), Some(server)) = (
            proposal.postgresql.as_ref().and_then(|p| p.connections),
            observed_number(observed, "postgres_connections"),
        ) && n > server
        {
            problems.push((
                Some("connections".into()),
                format!("PostgreSQL takes {server} connections in all; choose at most {server}."),
            ));
        }
        let rows = observed["rows"].as_array().cloned().unwrap_or_default();
        for e in &proposal.engines {
            let taken = rows
                .iter()
                .any(|r| r["project"] == name && r["engine"] == e.as_str());
            if taken {
                problems.push((
                    Some("name".into()),
                    format!("{name} already has a {} database.", e.title()),
                ));
            }
        }
        if problems.is_empty() {
            Ok(proposal)
        } else {
            Err(invalid(&problems))
        }
    }
}

/// What the host holds now, for the checks of a new project.
async fn current(state: &AppState, server_id: i64) -> Result<Value, ApiError> {
    let read = hosts(state)?
        .observe(
            server_id,
            "databases",
            &Request::new(new_id(), Action::Databases),
        )
        .await
        .map_err(call_error)?;
    if !read.live {
        return Err(message(
            StatusCode::BAD_GATEWAY,
            read.error
                .unwrap_or_else(|| "The database host cannot be reached.".into()),
        ));
    }
    Ok(read.data)
}

pub(super) async fn check(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    Json(input): Json<ProjectInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let observed = current(&state, row.id).await?;
    let proposal = input.check(&observed)?;
    let mut out = serde_json::to_value(&proposal).map_err(internal)?;
    if let Some(redis) = &proposal.redis {
        out["redis_room"] = json!(redis_room(&observed, redis.memory_mb));
    }
    Ok(ok(out).into_response())
}

/// Room for a new Redis of `memory_mb` beside the host's others; none while the host cannot say.
fn redis_room(observed: &Value, memory_mb: u32) -> Option<coolify_dbhost::redis::Room> {
    let left = observed["redis_budget_mb"].as_i64()?;
    let limits: Vec<u64> = observed["rows"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|r| r["engine"] == Engine::Redis.as_str())
                .filter_map(|r| r["memory_mb"].as_u64())
                .collect()
        })
        .unwrap_or_default();
    Some(coolify_dbhost::redis::room(left, &limits, memory_mb))
}

pub(super) async fn create(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path(uuid): Path<String>,
    meta: Meta,
    Json(input): Json<ProjectInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let proposal = input.check(&current(&state, row.id).await?)?;
    let prefix = proposal.mysql.as_ref().map_or("", |m| m.prefix.as_str());
    let mut task = Task::new(Action::DatabaseCreate);
    task.args.insert("name".into(), json!(proposal.name));
    task.args.insert("engines".into(), json!(proposal.engines));
    task.args.insert("prefix".into(), json!(prefix));
    let mut summary =
        json!({ "name": proposal.name, "engines": proposal.engines, "prefix": prefix });
    if let Some(pg) = &proposal.postgresql {
        task.args.insert("extensions".into(), json!(pg.extensions));
        task.args
            .insert("connections".into(), json!(pg.connections));
        summary["extensions"] = json!(pg.extensions);
        summary["connections"] = json!(pg.connections);
    }
    // The limit the check showed, so the task does not depend on the host's default changing meanwhile.
    if let Some(redis) = &proposal.redis {
        task.args.insert("memory_mb".into(), json!(redis.memory_mb));
        task.args.insert("cache".into(), json!(redis.cache));
        summary["memory_mb"] = json!(redis.memory_mb);
        summary["cache"] = json!(redis.cache);
    }
    task.summary = summary;
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

pub(super) async fn test(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project, engine)): Path<(String, String, String)>,
    meta: Meta,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let engine = project_path(&project, &engine)?;
    let mut task = Task::new(Action::DatabaseTest);
    task.args.insert("project".into(), json!(project));
    task.args.insert("engine".into(), json!(engine));
    task.summary = json!({ "project": project, "engine": engine });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

#[derive(Deserialize)]
pub(super) struct ConfirmInput {
    #[serde(default)]
    confirm: String,
}

pub(super) async fn password(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project, engine)): Path<(String, String, String)>,
    meta: Meta,
    Json(input): Json<ConfirmInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let engine = project_path(&project, &engine)?;
    if input.confirm != project {
        return Err(invalid(&[(
            Some("confirm".into()),
            "Type the project name to confirm.".into(),
        )]));
    }
    let mut task = Task::new(Action::DatabaseRotate);
    task.args.insert("project".into(), json!(project));
    task.args.insert("engine".into(), json!(engine));
    task.confirm = Some(input.confirm);
    task.summary = json!({ "project": project, "engine": engine });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

#[derive(Deserialize)]
pub(super) struct DeleteInput {
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    drop: bool,
}

pub(super) async fn delete(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project, engine)): Path<(String, String, String)>,
    meta: Meta,
    Json(input): Json<DeleteInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let engine = project_path(&project, &engine)?;
    if input.confirm != project {
        return Err(invalid(&[(
            Some("confirm".into()),
            "Type the project name to confirm.".into(),
        )]));
    }
    if !crate::ui::password_confirmed(&state, ctx.user_id, input.password.as_deref()).await? {
        return Err(invalid(&[(
            Some("password".into()),
            "The provided password is incorrect.".into(),
        )]));
    }
    // A PostgreSQL project is its role and its database, a Redis its container: both go with their data.
    let drop = input.drop || engine != Engine::Mysql;
    let mut task = Task::new(Action::DatabaseDelete);
    task.args.insert("project".into(), json!(project));
    task.args.insert("engine".into(), json!(engine));
    task.args.insert("drop".into(), json!(drop));
    task.confirm = Some(input.confirm);
    task.summary = json!({ "project": project, "engine": engine, "drop": drop });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

/// The project's Redis row in what the host holds now; 404 when it has none.
fn redis_row(observed: &Value, project: &str) -> Result<Value, ApiError> {
    if !valid_project_name(project) {
        return Err(no_redis());
    }
    observed["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["project"] == project && r["engine"] == Engine::Redis.as_str())
        })
        .cloned()
        .ok_or_else(no_redis)
}

fn no_redis() -> ApiError {
    message(StatusCode::NOT_FOUND, "This project has no Redis.")
}

#[derive(Deserialize)]
pub(super) struct AllowInput {
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default)]
    port: Option<Value>,
}

impl AllowInput {
    /// The port asked for, if any, and the sources, checked as the port guard checks them.
    fn check(&self, observed: &Value) -> Result<(Option<u16>, Vec<String>), ApiError> {
        let port = match &self.port {
            None | Some(Value::Null) => None,
            Some(v) => {
                let text = match v {
                    Value::String(s) => s.trim().to_owned(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                };
                let (port, _) = coolify_dbhost::firewall::parse_port(&text)
                    .map_err(|m| invalid(&[(Some("port".into()), m)]))?;
                Some(port)
            }
        };
        let sources: Vec<String> = self
            .sources
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
        let probe_port = port.map_or_else(|| "26379".to_owned(), |p| p.to_string());
        coolify_dbhost::firewall::CustomRules::default()
            .allow(&probe_port, &refs)
            .map_err(|m| invalid(&[(Some("sources".into()), m)]))?;
        if observed["public_host"].as_str().is_none_or(str::is_empty) {
            return Err(message(
                StatusCode::CONFLICT,
                "Set the public host name in the settings first: clients outside this server verify it against the certificate.",
            ));
        }
        Ok((port, sources))
    }
}

pub(super) async fn redis_allow(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project)): Path<(String, String)>,
    meta: Meta,
    Json(input): Json<AllowInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let observed = current(&state, row.id).await?;
    let current_row = redis_row(&observed, &project)?;
    let (port, sources) = input.check(&observed)?;
    if let (Some(open), Some(asked)) = (current_row["port"].as_u64(), port)
        && open != u64::from(asked)
    {
        return Err(invalid(&[(
            Some("port".into()),
            format!("This Redis already uses port {open}; close it first."),
        )]));
    }
    let mut task = Task::new(Action::DatabaseAllow);
    task.args.insert("project".into(), json!(project));
    task.args.insert("sources".into(), json!(sources));
    if let Some(port) = port {
        task.args.insert("port".into(), json!(port.to_string()));
    }
    task.summary =
        json!({ "project": project, "engine": Engine::Redis, "port": port, "sources": sources });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

pub(super) async fn redis_deny(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project)): Path<(String, String)>,
    meta: Meta,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    redis_row(&current(&state, row.id).await?, &project)?;
    let mut task = Task::new(Action::DatabaseDeny);
    task.args.insert("project".into(), json!(project));
    task.summary = json!({ "project": project, "engine": Engine::Redis });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

#[derive(Deserialize)]
pub(super) struct MemoryInput {
    #[serde(default)]
    memory_mb: Option<Value>,
}

impl MemoryInput {
    /// The new limit: in range, and for a durable Redis room for its data.
    fn check(&self, project: &str, current_row: &Value) -> Result<u32, ApiError> {
        let mb = self
            .memory_mb
            .as_ref()
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        let problem = |m: String| invalid(&[(Some("memory_mb".into()), m)]);
        let mb = mb.ok_or_else(|| problem("Give the memory limit in MB.".into()))?;
        coolify_dbhost::redis::RedisProject::new(project, mb, false)
            .map_err(|m| problem(sentence(&m)))?;
        let cache = current_row["cache"].as_bool().unwrap_or(false);
        if !cache && let Some(bytes) = current_row["bytes"].as_u64() {
            coolify_dbhost::redis::fits(bytes / 1_048_576 + 1, mb)
                .map_err(|m| problem(sentence(&m)))?;
        }
        Ok(mb)
    }
}

/// A message of the shared rules as a sentence for the form.
fn sentence(m: &str) -> String {
    let mut out: String = m
        .chars()
        .take(1)
        .flat_map(char::to_uppercase)
        .chain(m.chars().skip(1))
        .collect();
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

pub(super) async fn redis_memory(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((uuid, project)): Path<(String, String)>,
    meta: Meta,
    Json(input): Json<MemoryInput>,
) -> ApiResult {
    let (row, _) = changeable(&state, &ctx, &uuid).await?;
    let current_row = redis_row(&current(&state, row.id).await?, &project)?;
    let mb = input.check(&project, &current_row)?;
    let mut task = Task::new(Action::DatabaseResize);
    task.args.insert("project".into(), json!(project));
    task.args.insert("memory_mb".into(), json!(mb));
    task.summary = json!({
        "project": project,
        "engine": Engine::Redis,
        "memory_mb": mb,
        "from": current_row["memory_mb"],
    });
    let job = hosts(&state)?
        .start(&actor(&ctx, meta), row.id, task)
        .await
        .map_err(start_error)?;
    Ok(accepted(json!({ "job": job })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_of_an_engine_coolify_rs_does_not_know_are_left_out() {
        let mut data = json!({
            "rows": [
                {"project": "shop", "engine": "mysql"},
                {"project": "evil", "engine": "<img src=x onerror=alert(1)>"},
                {"project": "odd"},
            ],
            "engines": [{"engine": "redis", "state": "healthy"}, {"engine": "mongodb"}],
            "all": [{"engine": "postgresql", "database": "blog"}, {"engine": 7}],
            "pitr": {"mysql": {}},
        });
        known_engines(&mut data);
        assert_eq!(
            data["rows"],
            json!([{"project": "shop", "engine": "mysql"}])
        );
        assert_eq!(
            data["engines"],
            json!([{"engine": "redis", "state": "healthy"}])
        );
        assert_eq!(
            data["all"],
            json!([{"engine": "postgresql", "database": "blog"}])
        );
        assert_eq!(data["pitr"], json!({"mysql": {}}));
    }

    #[test]
    fn a_path_needs_a_project_name_and_an_engine() {
        assert!(project_path("shop", "mysql").is_ok());
        assert!(project_path("Shop", "mysql").is_err());
        assert!(project_path("shop", "oracle").is_err());
        assert!(project_path("../x", "mysql").is_err());
    }

    #[test]
    fn a_new_project_is_checked_against_what_the_host_holds() {
        let observed = json!({
            "available": ["mysql"],
            "rows": [{"project": "shop", "engine": "mysql"}],
        });
        let input = |name: &str, engines: &[&str], prefix: &str| ProjectInput {
            name: name.into(),
            engines: engines.iter().map(|e| (*e).to_owned()).collect(),
            prefix: prefix.into(),
            extensions: Vec::new(),
            connections: None,
            memory_mb: None,
            cache: false,
        };
        let p = input("blog", &["mysql"], "blog_t_")
            .check(&observed)
            .ok()
            .unwrap();
        assert_eq!(p.mysql.unwrap().database, "blog");
        assert!(input("shop", &["mysql"], "").check(&observed).is_err());
        assert!(input("blog", &["postgresql"], "").check(&observed).is_err());
        assert!(input("blog", &["oracle"], "").check(&observed).is_err());
        assert!(input("blog", &["mysql"], "nope").check(&observed).is_err());
    }

    #[test]
    fn postgresql_and_redis_options_are_checked_with_the_hosts_limits() {
        let observed = json!({
            "available": ["mysql", "postgresql", "redis"],
            "rows": [],
            "redis_memory_mb": 256,
            "postgres_connections": 100,
        });
        let input = |engines: &[&str]| ProjectInput {
            name: "shop".into(),
            engines: engines.iter().map(|e| (*e).to_owned()).collect(),
            prefix: String::new(),
            extensions: Vec::new(),
            connections: None,
            memory_mb: None,
            cache: false,
        };
        let p = input(&["postgresql", "redis"])
            .check(&observed)
            .ok()
            .unwrap();
        assert_eq!(p.redis.unwrap().memory_mb, 256);
        let mut many = input(&["postgresql"]);
        many.connections = Some(101);
        assert!(many.check(&observed).is_err());
        many.connections = Some(100);
        assert!(many.check(&observed).is_ok());
        let mut cache = input(&["redis"]);
        cache.memory_mb = Some(64);
        cache.cache = true;
        let r = cache.check(&observed).ok().unwrap().redis.unwrap();
        assert_eq!((r.memory_mb, r.cache), (64, true));
        let mut wrong = input(&["mysql"]);
        wrong.extensions = vec!["vector".into()];
        assert!(wrong.check(&observed).is_err());
    }

    #[test]
    fn room_for_a_redis_counts_the_others_on_the_host() {
        let observed = json!({
            "redis_budget_mb": 1900,
            "rows": [
                {"engine": "redis", "memory_mb": 256},
                {"engine": "mysql", "memory_mb": null},
            ],
        });
        let room = redis_room(&observed, 256).unwrap();
        assert!(room.fits);
        assert_eq!(room.more, 5);
        assert!(redis_room(&json!({"rows": []}), 256).is_none());
    }

    #[test]
    fn a_new_redis_limit_leaves_room_for_the_data() {
        let durable = json!({"cache": false, "bytes": 42_991_616, "memory_mb": 192});
        let input = |mb: u64| MemoryInput {
            memory_mb: Some(json!(mb)),
        };
        assert!(input(48).check("shop", &durable).is_err());
        assert_eq!(input(71).check("shop", &durable).ok(), Some(71));
        let cache = json!({"cache": true, "bytes": 42_991_616});
        assert_eq!(input(48).check("shop", &cache).ok(), Some(48));
        assert!(input(5).check("shop", &cache).is_err());
        assert!(
            MemoryInput { memory_mb: None }
                .check("shop", &cache)
                .is_err()
        );
    }
}
