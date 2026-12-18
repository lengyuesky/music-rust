//! 未来 /web/api 的统一错误响应，保持插件协议 4.3 的错误封装形状。
//! 当前静态占位不使用此错误类型，也不为未知 API 路径新增 JSON fallback。

use axum::{
    Json,
    response::{IntoResponse, Response},
};
use http::StatusCode;
use lxsc_proto::{ErrorCode, ErrorResponse, PluginError};

#[derive(Debug)]
pub(crate) struct WebError {
    status: StatusCode,
    error: PluginError,
}

impl WebError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let status =
            StatusCode::from_u16(code.http_status()).expect("协议错误码对应有效 HTTP 状态码");
        Self::with_status(status, code, message)
    }

    /// 个别接口可调整 HTTP 状态，稳定的机器错误码仍保持不变。
    pub(crate) fn with_status(
        status: StatusCode,
        code: ErrorCode,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            error: PluginError::new(code, message),
        }
    }

    pub(crate) fn from_protocol(error: PluginError) -> Self {
        let status =
            StatusCode::from_u16(error.code.http_status()).expect("协议错误码对应有效 HTTP 状态码");
        Self { status, error }
    }

    pub(crate) fn unauthorized() -> Self {
        Self::new(ErrorCode::Unauthorized, "用户尚未登录")
    }

    pub(crate) fn database(error: anyhow::Error) -> Self {
        tracing::error!(%error, "Web API 数据库操作失败");
        Self::new(ErrorCode::Internal, "数据操作失败")
    }
}

impl From<crate::auth::AuthError> for WebError {
    fn from(error: crate::auth::AuthError) -> Self {
        let error = error.into_protocol();
        Self {
            status: StatusCode::from_u16(error.code.http_status()).expect("有效的协议状态码"),
            error,
        }
    }
}

impl From<crate::settings::SettingsError> for WebError {
    fn from(error: crate::settings::SettingsError) -> Self {
        match error {
            crate::settings::SettingsError::Invalid(message) => {
                Self::new(ErrorCode::BadRequest, message)
            }
            crate::settings::SettingsError::Internal(error) => Self::database(error),
            crate::settings::SettingsError::Closed => {
                Self::new(ErrorCode::Unavailable, "宿主正在退出，不能修改运行时设置")
            }
            crate::settings::SettingsError::Network(error) => {
                tracing::warn!(%error, "设置已保存，但插件配置下发失败");
                Self::new(
                    ErrorCode::Unavailable,
                    "设置已保存，但部分插件网络配置下发失败；重启插件后会应用新配置",
                )
            }
        }
    }
}

impl From<crate::playback::PlaybackError> for WebError {
    fn from(error: crate::playback::PlaybackError) -> Self {
        Self {
            status: error.status(),
            error: error.0,
        }
    }
}

impl From<crate::sources::SourceError> for WebError {
    fn from(error: crate::sources::SourceError) -> Self {
        Self::from_protocol(error.0)
    }
}

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        let retry = self.error.retry_after_ms;
        let mut response = (self.status, Json(ErrorResponse::from(self.error))).into_response();
        if let Some(retry) = retry {
            response.headers_mut().insert(
                http::header::RETRY_AFTER,
                http::HeaderValue::from_str(&retry.div_ceil(1000).max(1).to_string())
                    .expect("重试秒数为整数"),
            );
        }
        super::security_headers(&mut response);
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::header;

    #[tokio::test]
    async fn errors_keep_the_protocol_envelope_and_explicit_status() {
        for (error, status, code, message) in [
            (
                WebError::new(ErrorCode::NotFound, "对象不存在"),
                StatusCode::NOT_FOUND,
                "not_found",
                "对象不存在",
            ),
            (
                WebError::with_status(StatusCode::BAD_GATEWAY, ErrorCode::Unavailable, "暂不可用"),
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "暂不可用",
            ),
        ] {
            let response = error.into_response();
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({ "error": { "code": code, "message": message } }),
            );
        }
    }
}
