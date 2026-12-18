//! 协议 8.7：必须关联当前插件的活动客户端请求，签发一次性封面票据。

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    routing::post,
};
use lxsc_proto::{
    host::{CoverPrepareRequest, CoverPrepareResponse},
    path::host as paths,
};

use crate::{AppState, coverart::CoverError};

use super::{ApiError, CallingPlugin, ClientRequestContext};

#[cfg(test)]
#[path = "cover_tests.rs"]
mod tests;

pub(super) fn router() -> Router<AppState> {
    Router::new().route(paths::COVER_PREPARE, post(cover_prepare))
}

async fn cover_prepare(
    State(state): State<AppState>,
    CallingPlugin(caller): CallingPlugin,
    ClientRequestContext(_context): ClientRequestContext,
    body: Result<Json<CoverPrepareRequest>, JsonRejection>,
) -> Result<Json<CoverPrepareResponse>, ApiError> {
    let request = super::json(body)?;
    let ticket = state.covers.prepare(&caller.id, request).await?;
    Ok(Json(CoverPrepareResponse { ticket }))
}

impl From<CoverError> for ApiError {
    fn from(error: CoverError) -> Self {
        if let CoverError::Database(cause) = &error {
            tracing::error!(%cause, "封面能力数据库读取失败");
        }
        Self::new(error.code(), error.message())
    }
}
