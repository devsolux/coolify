//! Database hosts (ADR 0016) on the API side: the guards Coolify's own handlers call, the bridge that gives
//! the task service Coolify's SSH targets, and the facts of the eligibility check.
//!
//! Nothing here is a port: Coolify has no database hosts. The guards are coolify-rs's own rule and apply
//! whether the feature is on or off (`docs/KNOWN_LIMITATIONS.md`).

use std::collections::HashSet;

use axum::http::StatusCode;
use coolify_db::servers::ServerRow;
use coolify_dbhost_control::eligibility::Candidate;
use coolify_dbhost_control::transport::BoxFuture;
use coolify_jobs::server::ServerInfo;
use coolify_remote::{HostKeyMode, Target};
use serde_json::Value;

use crate::response::ApiError;
use crate::state::AppState;

fn db_error(e: sqlx::Error) -> ApiError {
    ApiError::from(coolify_db::DbError::from(e))
}

/// Whether the server is enrolled as a database host.
pub(crate) async fn is_database_host(state: &AppState, server_id: i64) -> Result<bool, ApiError> {
    coolify_dbhost_control::guard::is_database_host(&state.db, server_id)
        .await
        .map_err(db_error)
}

/// Refuses with 422 and `message` when the server is a database host.
pub(crate) async fn refuse(
    state: &AppState,
    server_id: i64,
    message: &'static str,
) -> Result<(), ApiError> {
    if is_database_host(state, server_id).await? {
        return Err(ApiError::Message(StatusCode::UNPROCESSABLE_ENTITY, message));
    }
    Ok(())
}

/// Targets as every other command on a server builds them (`ServerInfo::target`): the saved key, the
/// connection settings and the host key check.
pub(crate) struct JobTargets {
    pub db: coolify_db::Db,
    pub jobs: coolify_jobs::Jobs,
}

impl coolify_dbhost_control::Targets for JobTargets {
    fn target(&self, server_id: i64) -> BoxFuture<'_, Result<Target, String>> {
        Box::pin(async move {
            let row = coolify_db::servers::find_by_id(&self.db, server_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("The server no longer exists.")?;
            ServerInfo::from_row(&row).target(&self.jobs).await
        })
    }
}

/// What the eligibility check reads about a server. `enrolled` holds the database hosts' server ids.
pub(crate) async fn candidate(
    state: &AppState,
    row: &ServerRow,
    enrolled: &HashSet<i64>,
) -> Result<Candidate, ApiError> {
    let info = ServerInfo::from_row(row);
    let saved = coolify_db::ssh_host_keys::load(&state.db, row.id).await?;
    // `hostKeyCheckingMode($server)`: the instance's mode (upstream's default `warn` when commands are not
    // configured), made stricter or switched off by the server's settings.
    let mode = match &state.jobs {
        Some(jobs) => coolify_jobs::server_ops::host_key::mode(jobs, saved.as_ref()),
        None => HostKeyMode::Warn.for_server(
            saved
                .as_ref()
                .is_some_and(|s| s.is_ssh_host_key_check_disabled),
            saved
                .as_ref()
                .is_some_and(|s| s.is_ssh_host_key_check_enforced),
        ),
    };
    let pinned = saved
        .as_ref()
        .and_then(|s| s.ssh_host_key.as_deref())
        .is_some_and(|k| !k.trim().is_empty());
    Ok(Candidate {
        localhost: crate::place_resource::is_localhost(row),
        user: info.user.clone(),
        functional: info.is_functional(),
        host_key_pinned: mode != HostKeyMode::Off && pinned,
        resources: coolify_db::servers::resource_count(&state.db, row.id).await?,
        proxy_type: row
            .record
            .get("proxy")
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        build_server: info.is_build_server(),
        swarm: info.is_swarm(),
        transferred: info.transferred,
        enrolled: enrolled.contains(&row.id),
    })
}

/// The servers enrolled as database hosts.
pub(crate) async fn enrolled(state: &AppState) -> Result<HashSet<i64>, ApiError> {
    coolify_dbhost_control::guard::database_host_ids(&state.db)
        .await
        .map_err(db_error)
}
