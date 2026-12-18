//! 登录用户网页取流与播放诊断查询；不写收听历史、实时播放或 H5 的统计表。

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    response::Response,
    routing::{get, post},
};
use http::{HeaderMap, HeaderValue, Method};
use lxsc_proto::{
    ErrorCode, Quality,
    host::{DeliveryPreference, PlaybackClient, PlaybackPrepareRequest, PlaybackPurpose},
};
use serde::{Deserialize, Serialize};

use super::{
    LoggedInUser, WebError,
    extract::{PageQuery, PageResponse, PositiveId, WebContext, WebJson},
};
use crate::{
    AppState,
    db::{PlaybackEvent, PlaybackLog, now_ms},
    media,
    router::ClientRequest,
};

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/stream/{id}", get(stream))
        .route("/playback/logs", get(logs))
        .route("/playback/logs/{id}", get(detail))
        .route("/playback/logs/{id}/events", get(events))
        .route("/playback/prefetch", post(prefetch))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PrefetchBody {
    track_id: String,
    quality: Option<Quality>,
}

async fn prefetch(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    context: WebContext,
    WebJson(body): WebJson<PrefetchBody>,
) -> Result<Json<crate::playback::PrefetchOutcome>, WebError> {
    if body.track_id.trim().is_empty() || body.track_id.len() > 256 {
        return Err(WebError::new(ErrorCode::BadRequest, "曲目 ID 格式无效"));
    }
    let context = Arc::new(ClientRequest {
        id: crate::secret::random_token(16),
        plugin_id: String::new(),
        method: Method::POST,
        headers: HeaderMap::new(),
        client_ip: context
            .address
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST.into()),
        secure: context.secure,
    });
    match state
        .playback
        .prefetch(user.id, body.track_id, body.quality, context)
        .await
    {
        Ok(outcome) => Ok(Json(outcome)),
        Err(error)
            if matches!(
                error.0.code,
                ErrorCode::BadRequest | ErrorCode::NotFound | ErrorCode::Internal
            ) =>
        {
            Err(WebError::from_protocol(error.0))
        }
        Err(_) => Ok(Json(crate::playback::PrefetchOutcome {
            warmed: false,
            cached: false,
        })),
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StreamQuery {
    quality: Option<Quality>,
    delivery: Option<DeliveryPreference>,
    purpose: Option<PlaybackPurpose>,
    record: Option<bool>,
    secure: Option<u8>,
    if_range: Option<String>,
}
async fn stream(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    context: WebContext,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    query: Result<Query<StreamQuery>, axum::extract::rejection::QueryRejection>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    let Path(track_id) =
        path.map_err(|_| WebError::new(ErrorCode::BadRequest, "曲目 ID 格式无效"))?;
    let Query(query) =
        query.map_err(|_| WebError::new(ErrorCode::BadRequest, "取流参数格式无效"))?;
    if query.secure.is_some_and(|value| value > 1) {
        return Err(WebError::new(ErrorCode::BadRequest, "secure 只能是 0 或 1"));
    }
    let purpose = query.purpose.unwrap_or(PlaybackPurpose::Stream);
    let context = Arc::new(ClientRequest {
        id: crate::secret::random_token(16),
        plugin_id: String::new(),
        method,
        headers,
        client_ip: context
            .address
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST.into()),
        secure: context.secure || query.secure == Some(1),
    });
    let request = PlaybackPrepareRequest {
        user_id: user.id,
        track_id,
        quality: query.quality,
        delivery: query.delivery.unwrap_or(DeliveryPreference::Auto),
        purpose,
        record: query.record.unwrap_or(true),
        client: PlaybackClient {
            name: "web".into(),
            session: None,
        },
        if_range: query.if_range,
    };
    let prepared = state
        .playback
        .prepare(request, None, context.clone())
        .await?;
    let disposition = (purpose == PlaybackPurpose::Download).then(|| {
        let extension = match prepared.media.content_type.as_str() {
            "audio/mpeg" => "mp3",
            "audio/flac" => "flac",
            "audio/ogg" => "ogg",
            "audio/wav" => "wav",
            "audio/mp4" => "m4a",
            "audio/aac" => "aac",
            _ => "audio",
        };
        let name = crate::sources::statistics_text(&prepared.track.name, 160);
        let filename = format!("{name}.{extension}");
        HeaderValue::from_str(&format!(
            "attachment; filename=\"audio.{extension}\"; filename*=UTF-8''{}",
            percent_encoding::utf8_percent_encode(&filename, percent_encoding::NON_ALPHANUMERIC)
        ))
        .expect("文件名已百分号编码")
    });
    Ok(media::deliver_web_audio(&state, &prepared.ticket, user.id, &context, disposition).await)
}

async fn logs(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    page: PageQuery,
) -> Result<Json<PageResponse<PlaybackLog>>, WebError> {
    let owner = (!user.is_admin).then_some(user.id);
    let (items, total) = state
        .db
        .playback_logs(owner, page.limit, page.offset(), now_ms())
        .await
        .map_err(WebError::database)?;
    Ok(Json(page.response(items, total)))
}
#[derive(Serialize)]
struct LogDetail {
    log: PlaybackLog,
    events: Vec<PlaybackEvent>,
}
async fn detail(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    PositiveId(id): PositiveId,
) -> Result<Json<LogDetail>, WebError> {
    let (log, events) = state
        .db
        .playback_log_detail(id, (!user.is_admin).then_some(user.id), now_ms())
        .await
        .map_err(WebError::database)?
        .ok_or_else(|| WebError::new(ErrorCode::NotFound, "播放诊断不存在"))?;
    Ok(Json(LogDetail { log, events }))
}
#[derive(Serialize)]
struct EventList {
    items: Vec<PlaybackEvent>,
}
async fn events(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    PositiveId(id): PositiveId,
) -> Result<Json<EventList>, WebError> {
    let (_, items) = state
        .db
        .playback_log_detail(id, (!user.is_admin).then_some(user.id), now_ms())
        .await
        .map_err(WebError::database)?
        .ok_or_else(|| WebError::new(ErrorCode::NotFound, "播放诊断不存在"))?;
    Ok(Json(EventList { items }))
}
