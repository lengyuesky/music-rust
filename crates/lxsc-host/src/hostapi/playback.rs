//! 协议 8.6：关联当前插件的活动请求，统一准备播放与签发一次性音频票据。

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    routing::post,
};
use lxsc_proto::{
    host::{PlaybackPrepareRequest, PlaybackPrepareResponse},
    path::host as paths,
};

use super::{ApiError, CallingPlugin, ClientRequestContext};
use crate::{AppState, playback::PlaybackError};

pub(super) fn router() -> Router<AppState> {
    Router::new().route(paths::PLAYBACK_PREPARE, post(playback_prepare))
}
async fn playback_prepare(
    State(state): State<AppState>,
    CallingPlugin(caller): CallingPlugin,
    ClientRequestContext(context): ClientRequestContext,
    body: Result<Json<PlaybackPrepareRequest>, JsonRejection>,
) -> Result<Json<PlaybackPrepareResponse>, ApiError> {
    let request = super::json(body)?;
    Ok(Json(
        state
            .playback
            .prepare(request, Some(&caller.id), context)
            .await?,
    ))
}
impl From<PlaybackError> for ApiError {
    fn from(error: PlaybackError) -> Self {
        Self {
            status: error.status(),
            error: error.0,
        }
    }
}
