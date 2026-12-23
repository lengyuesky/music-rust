//! 音源管理只做权限、入参和响应适配；装载、更新与调度全部进入共享服务。

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Path, Query, State},
    routing::{get, post},
};
use http::request::Parts;
use lxsc_proto::{Empty, ErrorCode, Quality, validate_platform_id};
use serde::{Deserialize, Serialize};

use super::{AdminUser, WebError, extract::WebJson};
use crate::{
    AppState,
    db::SourceView,
    playback::{DispatchPlan, SourceTest},
    sources::{CallStatistics, CreateInstance, InstancePatch, ScheduleStatus, SourcePlugin},
};

#[cfg(test)]
#[path = "sources_tests.rs"]
mod tests;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/sources", get(list))
        .route("/sources/dispatch", get(dispatch))
        .merge(
            Router::new()
                .route("/sources/instances", post(create))
                .route(
                    "/sources/instances/{id}",
                    get(detail).patch(edit).delete(delete),
                )
                .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/sources/instances/{id}/statistics", get(statistics))
        .route("/sources/instances/{id}/test", post(test_instance))
        .route("/sources/instances/{id}/check-update", post(check_update))
        .route("/sources/instances/{id}/reset-schedule", post(reset))
}

pub(crate) struct SourceId(pub(crate) String);
impl FromRequestParts<AppState> for SourceId {
    type Rejection = WebError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Path(id) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| WebError::new(ErrorCode::BadRequest, "实例 ID 格式无效"))?;
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(WebError::new(ErrorCode::BadRequest, "实例 ID 格式无效"));
        }
        Ok(Self(id))
    }
}
#[derive(Serialize)]
struct Plugins {
    items: Vec<SourcePlugin>,
}
#[derive(Serialize)]
struct Detail {
    #[serde(flatten)]
    instance: SourceView,
    schedule: Vec<ScheduleStatus>,
}
async fn list(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Plugins>, WebError> {
    Ok(Json(Plugins {
        items: state.sources.list()?,
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchQuery {
    platform: String,
    quality: Option<Quality>,
}
async fn dispatch(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    query: Result<Query<DispatchQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<DispatchPlan>, WebError> {
    let query = query.ok().map(|Query(query)| query);
    let Some(query) = query.filter(|query| validate_platform_id(&query.platform)) else {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "调度预览需要合法的 platform，quality 须为标准音质",
        ));
    };
    Ok(Json(
        state.playback.dispatch_plan(&query.platform, query.quality),
    ))
}
async fn detail(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    SourceId(id): SourceId,
) -> Result<Json<Detail>, WebError> {
    Ok(Json(Detail {
        instance: state.sources.view(&id)?,
        schedule: state.sources.schedule(&id)?,
    }))
}
async fn create(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    WebJson(input): WebJson<CreateInstance>,
) -> Result<Json<SourceView>, WebError> {
    Ok(Json(state.sources.create(input).await?))
}
async fn edit(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    SourceId(id): SourceId,
    WebJson(patch): WebJson<InstancePatch>,
) -> Result<Json<SourceView>, WebError> {
    Ok(Json(state.sources.update(&id, patch).await?))
}
async fn delete(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    SourceId(id): SourceId,
) -> Result<Json<Empty>, WebError> {
    state.sources.delete(&id).await?;
    Ok(Json(Empty {}))
}
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Window {
    hours: u32,
}
impl Default for Window {
    fn default() -> Self {
        Self { hours: 1 }
    }
}
async fn statistics(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    SourceId(id): SourceId,
    query: Result<Query<Window>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<CallStatistics>, WebError> {
    let Query(window) = query.map_err(|_| {
        WebError::new(
            ErrorCode::BadRequest,
            "统计窗口只能使用 hours=1 或 hours=24",
        )
    })?;
    if !matches!(window.hours, 1 | 24) {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "统计窗口只能使用 hours=1 或 hours=24",
        ));
    }
    Ok(Json(state.sources.call_statistics(&id, window.hours)?))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TestRequest {
    track_id: String,
    quality: Option<Quality>,
}
async fn test_instance(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    SourceId(id): SourceId,
    WebJson(request): WebJson<TestRequest>,
) -> Result<Json<SourceTest>, WebError> {
    Ok(Json(
        state
            .playback
            .test_source(user.id, &id, &request.track_id, request.quality)
            .await?,
    ))
}
async fn check_update(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    SourceId(id): SourceId,
) -> Result<Json<SourceView>, WebError> {
    Ok(Json(state.sources.check_update(&id).await?))
}
async fn reset(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    SourceId(id): SourceId,
) -> Result<Json<Empty>, WebError> {
    state.sources.reset_schedule(&id).await?;
    Ok(Json(Empty {}))
}
