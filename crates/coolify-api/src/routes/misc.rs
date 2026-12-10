//! `OtherController`: health, version, disable.

use axum::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use coolify_db::instance;
use serde_json::json;

use crate::auth::AuthCtx;
use crate::response::{ApiError, ApiResult, ok, text};
use crate::state::AppState;

/// `GET /api/health`: plain `OK`, deliberately without a version header.
pub async fn health() -> Response {
    text("OK".into())
}

/// `GET /api/v1/version`.
pub async fn version(State(state): State<AppState>) -> Response {
    text(state.version.clone())
}

/// `OtherController@post_required`.
pub async fn post_required() -> Response {
    ApiError::PostRequired.into_response()
}

/// `POST /api/v1/disable`: only tokens of the root team (`team_id === '0'`).
pub async fn disable_api(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
) -> ApiResult {
    // `! $request->user()?->can('update', instanceSettings())` (6f1905b7b): an instance admin.
    if ctx.team_id_raw != "0"
        || !coolify_db::instance_settings::is_instance_admin(&state.db, ctx.user_id).await?
    {
        return Err(ApiError::Message(
            StatusCode::FORBIDDEN,
            "You are not allowed to disable the API.",
        ));
    }
    instance::disable_api(&state.db, state.now()).await?;
    Ok(ok(json!({"message": "API disabled."})).into_response())
}

async fn set_mcp(
    state: &AppState,
    ctx: &AuthCtx,
    meta: &crate::audit::Meta,
    enabled: bool,
) -> ApiResult {
    let (word, past) = if enabled {
        ("enable", "enabled")
    } else {
        ("disable", "disabled")
    };
    if ctx.team_id_raw != "0"
        || !coolify_db::instance_settings::is_instance_admin(&state.db, ctx.user_id).await?
    {
        crate::audit::log(
            state,
            ctx,
            meta,
            &format!("api.mcp.{word}_denied"),
            json!({"team_id": ctx.team_id_raw}),
            "warning",
        )
        .await;
        return Err(ApiError::Message(
            StatusCode::FORBIDDEN,
            if enabled {
                "You are not allowed to enable the MCP server."
            } else {
                "You are not allowed to disable the MCP server."
            },
        ));
    }
    coolify_db::instance_settings::update(
        &state.db,
        &[(
            "is_mcp_server_enabled",
            coolify_db::servers::ColumnValue::Bool(enabled),
        )],
        state.now(),
    )
    .await?;
    crate::audit::log(
        state,
        ctx,
        meta,
        &format!("api.mcp.{past}"),
        json!({"team_id": ctx.team_id_raw}),
        "info",
    )
    .await;
    Ok(ok(json!({"message": format!("MCP server {past}.")})).into_response())
}

/// `OtherController::enable_mcp`.
pub async fn enable_mcp(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: crate::audit::Meta,
) -> ApiResult {
    set_mcp(&state, &ctx, &meta, true).await
}

/// `OtherController::disable_mcp`.
pub async fn disable_mcp(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    meta: crate::audit::Meta,
) -> ApiResult {
    set_mcp(&state, &ctx, &meta, false).await
}
