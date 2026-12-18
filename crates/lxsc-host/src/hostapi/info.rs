//! 协议 8.1：基本信息与运行时设置。

use axum::{Json, Router, extract::State, routing::get};
use lxsc_proto::{
    PROTOCOL_VERSION,
    host::{InfoResponse, SettingsResponse},
    path::host as paths,
};

use crate::AppState;

use super::ApiError;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(paths::INFO, get(info))
        .route(paths::SETTINGS, get(settings))
}

async fn info(State(state): State<AppState>) -> Result<Json<InfoResponse>, ApiError> {
    let server_id = state.db.server_id().await.map_err(ApiError::database)?;
    let server_name = state
        .db
        .setting("serverName")
        .await
        .map_err(ApiError::database)?
        .map(|raw| serde_json::from_str::<String>(&raw).unwrap_or(raw))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "lxsc".into());
    Ok(Json(InfoResponse {
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: PROTOCOL_VERSION,
        server_id,
        server_name,
    }))
}

async fn settings(State(state): State<AppState>) -> Result<Json<SettingsResponse>, ApiError> {
    let settings = state.settings.snapshot();
    Ok(Json(SettingsResponse {
        default_quality: settings.default_quality,
        search_limit: settings.search_limit,
        public_playlists: settings.public_playlists,
        platforms: settings.search_platforms(&state.supervisor.ready_platforms()),
    }))
}
