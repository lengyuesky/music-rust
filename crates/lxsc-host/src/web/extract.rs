//! Web API 的会话/管理员提取器，以及统一 JSON、路径 ID 和分页提取器。
//! 处理函数只需声明 LoggedInUser / AdminUser；身份不从正文、查询串或插件头读取。

use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Path, Query, Request},
};
use http::{HeaderMap, StatusCode, request::Parts};
use lxsc_proto::{ErrorCode, host::User};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{AppState, auth::COOKIE_NAME, router};

use super::WebError;

pub(crate) struct LoggedInUser(pub(crate) User);
pub(crate) struct AdminUser(pub(crate) User);

impl FromRequestParts<AppState> for LoggedInUser {
    type Rejection = WebError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = session_cookie(&parts.headers)?.ok_or_else(WebError::unauthorized)?;
        let user = state
            .auth
            .session_user(&token)
            .await?
            .ok_or_else(WebError::unauthorized)?;
        Ok(Self(user))
    }
}

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = WebError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let LoggedInUser(user) = LoggedInUser::from_request_parts(parts, state).await?;
        if !user.is_admin {
            return Err(WebError::new(ErrorCode::Forbidden, "仅管理员可访问"));
        }
        Ok(Self(user))
    }
}

pub(super) fn session_cookie(headers: &HeaderMap) -> Result<Option<String>, WebError> {
    let mut token = None;
    for header in headers.get_all(http::header::COOKIE) {
        let header = header.to_str().map_err(|_| WebError::unauthorized())?;
        for part in header.split(';') {
            if let Some((name, value)) = part.trim().split_once('=')
                && name == COOKIE_NAME
            {
                if token.is_some() {
                    return Err(WebError::unauthorized());
                }
                token = Some(value.to_owned());
            }
        }
    }
    Ok(token)
}

/// 复用 TCP 入口的可信代理判定；直接测试路由没有连接信息时不虚构 IP 或 HTTPS。
pub(super) struct WebContext {
    pub(super) address: Option<std::net::IpAddr>,
    pub(super) secure: bool,
    pub(super) has_query: bool,
}

impl FromRequestParts<AppState> for WebContext {
    type Rejection = WebError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let client = router::request_client(parts, &state.config);
        Ok(Self {
            address: client.map(|(address, _)| address),
            secure: client.is_some_and(|(_, secure)| secure),
            has_query: parts.uri.query().is_some(),
        })
    }
}

/// 避免 axum 内置拒绝返回纯文本；所有 JSON 解析错误使用同一 WebError 信封。
pub(crate) struct WebJson<T>(pub(crate) T);

impl<T: DeserializeOwned + Send> FromRequest<AppState> for WebJson<T> {
    type Rejection = WebError;

    async fn from_request(request: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                Err(WebError::with_status(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    ErrorCode::LimitExceeded,
                    "请求体超出上限",
                ))
            }
            Err(_) => Err(WebError::new(
                ErrorCode::BadRequest,
                "请求体必须符合接口的 JSON 格式",
            )),
        }
    }
}

/// 把 axum 查询串解析错误转换为统一的 Web JSON 错误信封。
pub(crate) struct WebQuery<T>(pub(crate) T);

impl<T: DeserializeOwned + Send> FromRequestParts<AppState> for WebQuery<T> {
    type Rejection = WebError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| WebError::new(ErrorCode::BadRequest, "查询参数格式无效"))
    }
}

pub(crate) struct PositiveId(pub(crate) i64);

impl FromRequestParts<AppState> for PositiveId {
    type Rejection = WebError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Path(id) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| WebError::new(ErrorCode::BadRequest, "对象 ID 无效"))?;
        let id = id
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| WebError::new(ErrorCode::BadRequest, "对象 ID 必须是正整数"))?;
        Ok(Self(id))
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(crate) struct PageQuery {
    pub(crate) page: u32,
    pub(crate) limit: u32,
}

impl Default for PageQuery {
    fn default() -> Self {
        Self { page: 1, limit: 50 }
    }
}

impl PageQuery {
    pub(crate) fn offset(&self) -> i64 {
        i64::from(self.page - 1) * i64::from(self.limit)
    }

    pub(crate) fn response<T>(&self, items: Vec<T>, total: u64) -> PageResponse<T> {
        let has_more = (self.offset() as u64).saturating_add(items.len() as u64) < total;
        PageResponse {
            items,
            total: Some(total),
            has_more,
        }
    }
}

impl FromRequestParts<AppState> for PageQuery {
    type Rejection = WebError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Query(query) = Query::<Self>::from_request_parts(parts, state)
            .await
            .map_err(|_| WebError::new(ErrorCode::BadRequest, "分页参数必须是整数"))?;
        if query.page == 0 || !(1..=200).contains(&query.limit) {
            return Err(WebError::new(
                ErrorCode::BadRequest,
                "page 从 1 开始，limit 须为 1–200",
            ));
        }
        Ok(query)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageResponse<T> {
    pub(crate) items: Vec<T>,
    pub(crate) total: Option<u64>,
    pub(crate) has_more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, response::IntoResponse as _};
    use http::{StatusCode, header};

    async fn rejects_with_or_without_cookie<T>()
    where
        T: FromRequestParts<AppState, Rejection = WebError>,
    {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::for_test(directory.path()).await;
        for cookie in [None, Some("lxsc_session=placeholder")] {
            let mut request = http::Request::builder().uri("/web/api/placeholder");
            if let Some(cookie) = cookie {
                request = request.header(header::COOKIE, cookie);
            }
            let (mut parts, _) = request.body(Body::empty()).unwrap().into_parts();
            let error = match T::from_request_parts(&mut parts, &state).await {
                Err(error) => error,
                Ok(_) => panic!("无效会话的提取器必须拒绝请求"),
            };
            let response = error.into_response();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({
                    "error": { "code": "unauthorized", "message": "用户尚未登录" }
                })
            );
        }
    }

    #[tokio::test]
    async fn logged_in_user_rejects_with_or_without_cookie() {
        rejects_with_or_without_cookie::<LoggedInUser>().await;
    }

    #[tokio::test]
    async fn admin_user_rejects_with_or_without_cookie() {
        rejects_with_or_without_cookie::<AdminUser>().await;
    }
}
