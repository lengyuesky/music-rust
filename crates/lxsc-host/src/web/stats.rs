//! Cookie 用户的听歌统计、播放历史与网页播放上报；网页上报 origin 固定为 web。

use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use lxsc_proto::host::{Empty, NowPlayingItem, PlaybackEvent, PlaybackReportRequest};
use serde::Deserialize;

use super::{
    LoggedInUser, WebError,
    extract::{PageQuery, PageResponse, WebJson, WebQuery},
    library::page,
};
use crate::{
    AppState,
    stats::{
        ArtistRank, HistoryItem, ListeningDay, ListeningStats, Origin, PlatformRank,
        ProgressRequest, RangeQuery, StatsError, TrackRank,
    },
};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/stats", get(summary).post(report))
        .route("/stats/daily", get(daily))
        .route("/stats/tracks", get(top_tracks))
        .route("/stats/artists", get(top_artists))
        .route("/stats/platforms", get(platforms))
        .route("/stats/now-playing", get(now_playing))
        .route("/stats/history", get(history))
        .route("/stats/report", post(report))
        .route("/stats/progress", post(progress))
        .route("/stats/db", get(db_metrics))
}
impl From<StatsError> for WebError {
    fn from(error: StatsError) -> Self {
        Self::from_protocol(error.0)
    }
}

async fn db_metrics(
    State(state): State<AppState>,
    _admin: super::AdminUser,
) -> Json<crate::db::DbMetricsSnapshot> {
    Json(state.db.metrics())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReportBody {
    track_id: String,
    event: PlaybackEvent,
    client: Option<String>,
    session_key: Option<String>,
    played_at: Option<i64>,
    duration_ms: Option<u64>,
}

async fn summary(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebQuery(query): WebQuery<RangeQuery>,
) -> Result<Json<ListeningStats>, WebError> {
    Ok(Json(state.stats.summary(user.id, query).await?))
}
async fn daily(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
    WebQuery(range): WebQuery<RangeQuery>,
) -> Result<Json<PageResponse<ListeningDay>>, WebError> {
    Ok(Json(page(
        state.stats.summary(user.id, range).await?.daily,
        &query,
    )))
}
async fn top_tracks(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
    WebQuery(range): WebQuery<RangeQuery>,
) -> Result<Json<PageResponse<TrackRank>>, WebError> {
    Ok(Json(page(
        state.stats.summary(user.id, range).await?.top_tracks,
        &query,
    )))
}
async fn top_artists(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
    WebQuery(range): WebQuery<RangeQuery>,
) -> Result<Json<PageResponse<ArtistRank>>, WebError> {
    Ok(Json(page(
        state.stats.summary(user.id, range).await?.top_artists,
        &query,
    )))
}
async fn platforms(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
    WebQuery(range): WebQuery<RangeQuery>,
) -> Result<Json<PageResponse<PlatformRank>>, WebError> {
    Ok(Json(page(
        state.stats.summary(user.id, range).await?.platforms,
        &query,
    )))
}
async fn now_playing(
    State(state): State<AppState>,
    _user: LoggedInUser,
    query: PageQuery,
) -> Result<Json<PageResponse<NowPlayingItem>>, WebError> {
    Ok(Json(page(state.stats.now_playing().await?, &query)))
}
async fn history(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
) -> Result<Json<PageResponse<HistoryItem>>, WebError> {
    let (items, total) = state
        .stats
        .history(user.id, query.limit, query.offset() as u64)
        .await?;
    Ok(Json(query.response(items, total)))
}
async fn report(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<ReportBody>,
) -> Result<Json<Empty>, WebError> {
    state
        .stats
        .report(
            PlaybackReportRequest {
                user_id: user.id,
                track_id: input.track_id,
                event: input.event,
                client: input.client.unwrap_or_else(|| "网页播放器".into()),
                session_key: input.session_key,
                played_at: input.played_at,
                duration_ms: input.duration_ms,
            },
            Origin::Web,
        )
        .await?;
    Ok(Json(Empty {}))
}
async fn progress(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<ProgressRequest>,
) -> Result<Json<Empty>, WebError> {
    state.stats.progress(user.id, input).await?;
    Ok(Json(Empty {}))
}
