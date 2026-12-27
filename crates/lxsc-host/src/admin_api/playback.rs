//! 全站播放日志筛选与一步式详情；只返回机器错误类别，不返回上游自由文本或直链。

use axum::{Json, extract::State};
use lxsc_proto::ErrorCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{AdminApiUser, operations::safe_json};
use crate::{
    AppState,
    db::{PlaybackEvent, PlaybackLog, PlaybackLogFilter, now_ms},
    web::{
        WebError,
        extract::{PageQuery, PositiveId, WebQuery},
    },
};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct LogQuery {
    outcome: Option<String>,
    track_id: Option<String>,
    instance_id: Option<String>,
}
pub(super) async fn list(
    State(state): State<AppState>,
    _: AdminApiUser,
    page: PageQuery,
    WebQuery(query): WebQuery<LogQuery>,
) -> Result<Json<Value>, WebError> {
    if query.outcome.as_deref().is_some_and(|outcome| {
        !matches!(
            outcome,
            "preparing" | "prepared" | "success" | "failed" | "interrupted"
        )
    }) || query
        .track_id
        .as_ref()
        .is_some_and(|id| id.is_empty() || id.len() > 256)
        || query
            .instance_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 64)
    {
        return Err(WebError::new(ErrorCode::BadRequest, "日志筛选参数无效"));
    }
    let (items, total) = state
        .db
        .playback_logs_filtered(
            None,
            page.limit,
            page.offset(),
            now_ms(),
            PlaybackLogFilter {
                outcome: query.outcome,
                track_id: query.track_id,
                instance_id: query.instance_id,
                only_failed: false,
            },
        )
        .await
        .map_err(WebError::database)?;
    safe_json(page.response(items, total))
}

pub(super) fn public_events(mut events: Vec<PlaybackEvent>) -> Vec<PlaybackEvent> {
    for event in &mut events {
        if let Some(error) = &mut event.error
            && matches!(ErrorCode::from(error.as_str()), ErrorCode::Unknown(_))
            && !matches!(
                error.as_str(),
                "budget_timeout"
                    | "cancelled"
                    | "client_cancelled"
                    | "shutdown"
                    | "length_mismatch"
                    | "early_eof"
                    | "upstream_read"
                    | "range_not_satisfiable"
                    | "request_mismatch"
                    | "decoder_unavailable"
                    | "invalid_audio"
                    | "incomplete_audio"
                    | "non_audio"
                    | "private_address"
                    | "expired"
                    | "upstream_status"
                    | "proxy_response"
                    | "paused"
                    | "no_source"
                    | "exhausted"
                    | "service_unavailable"
                    | "quota_exhausted"
                    | "network"
                    | "timeout"
            )
        {
            *error = "upstream_error".into();
        }
    }
    events
}

pub(super) async fn detail(
    State(state): State<AppState>,
    _: AdminApiUser,
    PositiveId(id): PositiveId,
) -> Result<Json<Value>, WebError> {
    let (log, events) = state
        .db
        .playback_log_detail(id, None, now_ms())
        .await
        .map_err(WebError::database)?
        .ok_or_else(|| WebError::new(ErrorCode::NotFound, "播放诊断不存在"))?;
    safe_json(json!({"log": log, "events": public_events(events)}))
}

#[derive(Serialize)]
pub(super) struct ExpandedLog {
    #[serde(flatten)]
    log: PlaybackLog,
    events: Vec<PlaybackEvent>,
}
pub(super) async fn recent(
    state: &AppState,
    limit: u32,
    only_failed: bool,
    now: i64,
) -> Result<Vec<ExpandedLog>, WebError> {
    let (items, _) = state
        .db
        .playback_logs_filtered(
            None,
            limit,
            0,
            now,
            PlaybackLogFilter {
                only_failed,
                ..Default::default()
            },
        )
        .await
        .map_err(WebError::database)?;
    let mut expanded = Vec::with_capacity(items.len());
    for item in items {
        if let Some((log, events)) = state
            .db
            .playback_log_detail(item.id, None, now)
            .await
            .map_err(WebError::database)?
        {
            expanded.push(ExpandedLog {
                log,
                events: public_events(events),
            });
        }
    }
    Ok(expanded)
}
