//! 已登录用户直接取封面，不经过服务插件票据；业务函数与会话提取器分离。

use axum::{
    Router,
    extract::{Query, State, rejection::QueryRejection},
    response::Response,
    routing::get,
};
use http::{HeaderMap, Method};
use lxsc_proto::{
    ErrorCode,
    host::{CoverTarget, User},
};
use serde::Deserialize;

use crate::{AppState, media};

use super::{LoggedInUser, WebError};

#[cfg(test)]
#[path = "cover_tests.rs"]
mod tests;

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/cover", get(cover))
}

#[derive(Deserialize)]
struct CoverQuery {
    target: String,
    size: Option<u32>,
}

async fn cover(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    method: Method,
    headers: HeaderMap,
    query: Result<Query<CoverQuery>, QueryRejection>,
) -> Result<Response, WebError> {
    let Query(query) =
        query.map_err(|_| WebError::new(ErrorCode::BadRequest, "封面查询参数无效"))?;
    let target = serde_json::from_str(&query.target).map_err(|_| {
        WebError::new(
            ErrorCode::BadRequest,
            "target 必须是六选一的封面目标 JSON 对象",
        )
    })?;
    cover_for_user(&state, &user, &target, query.size, &method, &headers).await
}

pub(crate) async fn cover_for_user(
    state: &AppState,
    user: &User,
    target: &CoverTarget,
    size: Option<u32>,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response, WebError> {
    media::serve_cover(state, user.id, target, size, method, headers, None)
        .await
        .map_err(|error| {
            if let crate::coverart::CoverError::Database(cause) = &error {
                tracing::error!(%cause, "网页封面数据库读取失败");
            }
            WebError::new(error.code(), error.message())
        })
}
