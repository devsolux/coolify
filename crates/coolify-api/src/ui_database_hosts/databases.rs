//! The Databases page of a database host: its projects, their databases and accounts.
//!
//! - `GET /ui/database-hosts/{server}/databases?all=`: one row per project and engine, the state of each engine,
//!   and with `all=1` every database on the host. The last read answers with its age when the host cannot be
//!   reached.
//! - `GET /ui/database-hosts/{server}/databases/{project}/{engine}` (owners and admins): the connection details.
//!   They hold the password, so coolify-rs reads them from the server each time, never keeps them, answers
//!   `Cache-Control: no-store`, and records in the audit log that they were viewed.
//! - `POST /ui/database-hosts/{server}/projects/check` `{name, engines, prefix}` (owners and admins): the checks
//!   of a new project as you type: 422 with per-field errors, or the names that result.
//! - `POST /ui/database-hosts/{server}/projects` `{name, engines, prefix}` (owners and admins): creates the
//!   project. 202 with the task.
//! - `POST /ui/database-hosts/{server}/databases/{project}/{engine}/test` (owners and admins): the self-test of the
//!   project's account. 202 with the task.
//! - `POST /ui/database-hosts/{server}/databases/{project}/{engine}/password` `{confirm}` (owners and admins): a new
//!   password, set at once; `confirm` is the project's name. 202 with the task.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use coolify_dbhost::config::valid_project_name;
use coolify_dbhost::projects::{Engine, propose};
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
    let read = dbhosts
        .observe(row.id, kind, &request)
        .await
        .map_err(call_error)?;
    let host = records::host_for_server(dbhosts.db(), row.id)
        .await
        .map_err(internal)?
        .unwrap_or(host);
    let mut out = serde_json::to_value(&read).map_err(internal)?;
    out["host"] = serde_json::to_value(&host).map_err(internal)?;
    out["admin"] = json!(ctx.is_team_admin());
    Ok(ok(out).into_response())
}

/// The project and engine of a path, checked here before the agent checks them again.
fn project_path(project: &str, engine: &str) -> Result<Engine, ApiError> {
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
        let proposal = propose(name, &engines, self.prefix.trim(), &available).map_err(|ps| {
            invalid(
                &ps.into_iter()
                    .map(|p| (Some(p.field.to_owned()), p.message))
                    .collect::<Vec<_>>(),
            )
        })?;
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
    let proposal = input.check(&current(&state, row.id).await?)?;
    Ok(ok(serde_json::to_value(&proposal).map_err(internal)?).into_response())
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
    task.summary = json!({ "name": proposal.name, "engines": proposal.engines, "prefix": prefix });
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
