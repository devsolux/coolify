//! The step `ServersController::delete_server` and `Server\\Delete::delete` share after their checks.

use coolify_db::servers::{self, ServerRow};
use coolify_jobs::cloud::DeleteFrom;

use crate::response::ApiError;
use crate::state::AppState;

/// `$server->delete()` and `DeleteServer::dispatch` with `removeResourcesFromServer` left at its
/// default (`true`), as `Server\Delete::delete` does. `force` is checked by the callers:
/// `DeleteServer` deletes the primary resources of the server whenever it has any. The API
/// (`ServersController::delete_server`) calls [`delete_removing`] with its
/// `?remove_resources_from_server`.
pub async fn delete(
    state: &AppState,
    row: ServerRow,
    _force: bool,
    from: DeleteFrom,
) -> Result<(), ApiError> {
    delete_removing(state, row, from, true).await
}

/// `$server->delete()` and `DeleteServer::dispatch(..., $removeResourcesFromServer)`. Without a
/// job runner, which only tests lack, the rows go at once.
pub async fn delete_removing(
    state: &AppState,
    row: ServerRow,
    from: DeleteFrom,
    remove_resources_from_server: bool,
) -> Result<(), ApiError> {
    crate::database_hosts::refuse(state, row.id, coolify_dbhost_control::guard::DELETE_REFUSED)
        .await?;
    match &state.jobs {
        Some(jobs) => {
            jobs.delete_server(row, from, remove_resources_from_server)
                .await?
        }
        None => {
            servers::soft_delete(&state.db, row.id, state.now()).await?;
            servers::force_delete(&state.db, row.id).await?;
        }
    }
    Ok(())
}
