//! 独立的管理员自动化边界：仅用户 API key 的 Bearer 认证，不接受浏览器会话。
//! 领域操作复用 AppState 与 Web 脱敏适配，不改变 /web/api 的 Cookie/CSRF 契约。

mod capabilities;
mod diagnostics;
mod operations;
mod playback;
#[cfg(test)]
mod tests;

use axum::{
    Router,
    extract::{DefaultBodyLimit, FromRequestParts, OriginalUri, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use http::{HeaderValue, Method, StatusCode, header, request::Parts};
use lxsc_proto::{
    ErrorCode,
    host::{AuthVerifyRequest, User},
};

use crate::{
    AppState, router as ingress,
    web::{self, WebError},
};

#[derive(Clone)]
pub(crate) struct AdminApiUser(pub(crate) User);

impl FromRequestParts<AppState> for AdminApiUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        // 路由中间件已经完成实时权限校验，只在此请求内复用，绝不创建 Cookie 会话。
        if let Some(user) = parts.extensions.get::<Self>() {
            return Ok(user.clone());
        }
        let unauthorized = || {
            authentication_error(WebError::new(
                ErrorCode::Unauthorized,
                "请使用 Authorization: Bearer <API_KEY> 认证",
            ))
        };
        if parts.uri.query().is_some_and(|query| {
            url::form_urlencoded::parse(query.as_bytes()).any(|(name, _)| {
                matches!(
                    name.to_ascii_lowercase().as_str(),
                    "apikey"
                        | "api_key"
                        | "api-key"
                        | "key"
                        | "token"
                        | "access_token"
                        | "authorization"
                )
            })
        }) {
            return Err(unauthorized());
        }
        let value = ingress::single_header(&parts.headers, header::AUTHORIZATION.as_str())
            .map_err(|_| unauthorized())?
            .and_then(|value| value.to_str().ok())
            .ok_or_else(unauthorized)?;
        let (scheme, token) = value.split_once(' ').ok_or_else(unauthorized)?;
        if !scheme.eq_ignore_ascii_case("bearer")
            || token.is_empty()
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
        {
            return Err(unauthorized());
        }
        let address = ingress::request_client(parts, &state.config).map(|(address, _)| address);
        let user = state
            .auth
            .verify(
                &AuthVerifyRequest::ApiKey {
                    api_key: token.to_owned(),
                },
                address,
            )
            .await
            .map_err(|error| authentication_error(error.into()))?;
        if !user.is_admin {
            return Err(WebError::new(ErrorCode::Forbidden, "仅管理员可访问").into_response());
        }
        Ok(Self(user))
    }
}

fn authentication_error(error: WebError) -> Response {
    let mut response = error.into_response();
    if response.status() == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

pub(crate) fn router(state: AppState) -> Router<AppState> {
    let api = Router::new()
        .route("/", get(capabilities::read))
        .route("/capabilities", get(capabilities::read))
        .route("/diagnostics", get(diagnostics::read))
        .route("/plugins", get(operations::plugins))
        .route("/plugins/index", get(operations::plugin_index))
        .route("/plugins/{id}", get(operations::plugin))
        .route("/plugins/{id}/enable", post(operations::enable))
        .route("/plugins/{id}/disable", post(operations::disable))
        .route("/plugins/{id}/restart", post(operations::restart))
        .route(
            "/plugins/{id}/settings",
            axum::routing::patch(operations::plugin_settings),
        )
        .route("/sources", get(operations::sources))
        .route("/sources/instances", post(operations::create_instance))
        .route(
            "/sources/instances/{id}",
            get(operations::instance)
                .patch(operations::edit_instance)
                .delete(operations::delete_instance),
        )
        .route(
            "/sources/instances/{id}/statistics",
            get(operations::statistics),
        )
        .route(
            "/sources/instances/{id}/test",
            post(operations::test_instance),
        )
        .route(
            "/sources/instances/{id}/reset-schedule",
            post(operations::reset),
        )
        .route(
            "/sources/instances/{id}/check-update",
            post(operations::check_update),
        )
        .route("/playback/logs", get(playback::list))
        .route("/playback/logs/{id}", get(playback::detail))
        .route("/catalog/search", get(operations::search))
        .route(
            "/settings",
            get(operations::settings).patch(operations::edit_settings),
        )
        .route("/stats/db", get(operations::db_metrics))
        .route("/stats/now-playing", get(operations::now_playing))
        .route("/users", get(operations::users))
        .route("/backups", get(operations::backups))
        .fallback(missing)
        .method_not_allowed_fallback(wrong_method);
    Router::new()
        .route("/api/admin/", get(capabilities::read))
        .nest("/api/admin", api)
        .method_not_allowed_fallback(wrong_method)
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        // layer 而非 route_layer，未知路径与方法拒绝同样经过鉴权和安全响应头。
        .layer(middleware::from_fn_with_state(state, protect))
}

async fn protect(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let mut response = match AdminApiUser::from_request_parts(&mut parts, &state).await {
        Err(response) => response,
        Ok(admin) => {
            if matches!(
                parts.method,
                Method::POST | Method::PATCH | Method::PUT | Method::DELETE
            ) {
                let path = parts
                    .extensions
                    .get::<OriginalUri>()
                    .map_or(parts.uri.path(), |uri| uri.0.path());
                // 只记录路径，绝不记录查询、头、正文或凭据。
                tracing::info!(user_id = admin.0.id, user_name = %admin.0.name,
                    method = %parts.method, path, "管理员 API 运维操作");
            }
            parts.extensions.insert(admin);
            next.run(Request::from_parts(parts, body)).await
        }
    };
    web::security_headers(&mut response);
    response
}

async fn missing() -> WebError {
    WebError::new(ErrorCode::NotFound, "接口不存在")
}
async fn wrong_method() -> WebError {
    WebError::with_status(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorCode::BadRequest,
        "请求方法不匹配",
    )
}
