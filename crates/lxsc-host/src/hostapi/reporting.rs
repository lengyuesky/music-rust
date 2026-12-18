//! 协议 8.5 的四个播放上报/历史接口，服务插件的上报固定归入 client。

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    routing::post,
};
use lxsc_proto::{host::*, path::host as paths};

use super::{ApiError, CallingPlugin, json};
use crate::{
    AppState,
    stats::{Origin, StatsError},
};

type Input<T> = Result<Json<T>, JsonRejection>;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(paths::PLAYBACK_REPORT, post(playback_report))
        .route(paths::PLAYBACK_NOW_PLAYING, post(playback_now_playing))
        .route(paths::HISTORY_RECENT, post(history_recent))
        .route(paths::HISTORY_FREQUENT, post(history_frequent))
}
impl From<StatsError> for ApiError {
    fn from(error: StatsError) -> Self {
        Self {
            status: http::StatusCode::from_u16(error.0.code.http_status()).expect("有效协议状态码"),
            error: error.0,
        }
    }
}
async fn playback_report(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<PlaybackReportRequest>,
) -> Result<Json<Empty>, ApiError> {
    state.stats.report(json(input)?, Origin::Client).await?;
    Ok(Json(Empty {}))
}
async fn playback_now_playing(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<Empty>,
) -> Result<Json<NowPlayingResponse>, ApiError> {
    json(input)?;
    Ok(Json(NowPlayingResponse {
        items: state.stats.now_playing().await?,
    }))
}
async fn history_recent(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<HistoryRequest>,
) -> Result<Json<IdsResponse>, ApiError> {
    Ok(Json(IdsResponse {
        ids: state.stats.recent(json(input)?).await?,
    }))
}
async fn history_frequent(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<HistoryRequest>,
) -> Result<Json<IdsResponse>, ApiError> {
    Ok(Json(IdsResponse {
        ids: state.stats.frequent(json(input)?).await?,
    }))
}
