//! 管理员读写运行时设置；登录用户只能改自己的默认音质。

use axum::{
    Json, Router,
    extract::State,
    routing::{get, put},
};
use lxsc_proto::{
    Quality, Settings,
    host::{PlatformInfo, UserResponse},
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    db::UserPatch,
    settings::{KEYS, SettingsValues},
};

use super::{AdminUser, LoggedInUser, WebError, extract::WebJson};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/settings", get(read).put(update))
        .route("/settings/quality", put(quality))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SettingsView {
    settings: SettingsValues,
    configured: Vec<&'static str>,
    platforms: Vec<PlatformInfo>,
    search_platforms: Vec<PlatformInfo>,
    board_platforms: Vec<PlatformInfo>,
}

pub(crate) fn view(state: &AppState) -> SettingsView {
    let settings = state.settings.snapshot();
    let ready = state.supervisor.ready_platforms();
    SettingsView {
        settings: (*settings).clone(),
        configured: KEYS
            .iter()
            .copied()
            .filter(|key| settings.is_configured(key))
            .collect(),
        platforms: ready
            .iter()
            .map(|platform| PlatformInfo {
                id: platform.id.clone(),
                name: platform.name.clone(),
            })
            .collect(),
        search_platforms: settings.search_platforms(&ready),
        board_platforms: settings.board_platforms(&ready),
    }
}

async fn read(State(state): State<AppState>, _admin: AdminUser) -> Json<SettingsView> {
    Json(view(&state))
}

async fn update(
    State(state): State<AppState>,
    _admin: AdminUser,
    WebJson(patch): WebJson<Settings>,
) -> Result<Json<SettingsView>, WebError> {
    state.settings.update(patch).await?;
    Ok(Json(view(&state)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QualityChange {
    quality: Quality,
}

async fn quality(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(body): WebJson<QualityChange>,
) -> Result<Json<UserResponse>, WebError> {
    let user = state
        .auth
        .update_user(
            user.id,
            UserPatch {
                quality: Some(body.quality),
                ..Default::default()
            },
        )
        .await?;
    Ok(Json(UserResponse { user }))
}
