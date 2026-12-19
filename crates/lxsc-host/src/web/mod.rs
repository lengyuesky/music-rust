//! Web 静态入口与 /web/api 总路由。
//!
//! 领域处理函数使用 LoggedInUser / AdminUser 完成会话与权限校验；总路由统一对已注册
//! 接口加 CSRF 防护、正文上限和不缓存响应头。未知 API 统一返回 JSON 404。
//! 静态资源由 router 在未解码的 /web 完整路径段判断后调用。

mod assets;
mod auth;
mod backups;
mod catalog;
mod cover;
#[cfg(test)]
mod h1_tests;
pub(crate) mod library;
pub(crate) mod plugins;
pub(crate) mod settings;
pub(crate) mod sources;
mod stats;
mod stream;
mod users;

pub(crate) mod error;
pub(crate) mod extract;

use axum::{
    Router,
    extract::{DefaultBodyLimit, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use http::{HeaderValue, Method, StatusCode, header};
use lxsc_proto::ErrorCode;

use crate::{AppState, router};

pub(crate) use error::WebError;
pub(crate) use extract::{AdminUser, LoggedInUser};

/// 返回仍待注入 AppState 的路由，由客户端入口统一提供同一份状态。
pub(crate) fn router(state: AppState) -> Router<AppState> {
    let api = Router::new()
        .merge(auth::router())
        .merge(users::router())
        .merge(settings::router())
        .merge(plugins::router())
        .merge(backups::router())
        .merge(sources::router())
        .merge(catalog::router())
        .merge(cover::router())
        .merge(library::router())
        .merge(stats::router())
        .merge(stream::router())
        .method_not_allowed_fallback(|| async {
            WebError::with_status(
                StatusCode::METHOD_NOT_ALLOWED,
                ErrorCode::BadRequest,
                "请求方法不匹配",
            )
        })
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        // 已注册接口统一校验同源写入；未注册接口不执行领域操作，直接返回 JSON 404。
        .route_layer(middleware::from_fn_with_state(state, protect_api));
    mount_api(api)
}

async fn protect_api(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, WebError> {
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        let (parts, body) = request.into_parts();
        let secure =
            router::request_client(&parts, &state.config).is_some_and(|(_, secure)| secure);
        let origin = router::single_header(&parts.headers, "origin")
            .map_err(|_| WebError::new(ErrorCode::Forbidden, "仅允许同源请求"))?;
        let site = router::single_header(&parts.headers, "sec-fetch-site")
            .map_err(|_| WebError::new(ErrorCode::Forbidden, "仅允许同源请求"))?;
        if site.is_some_and(|site| !site.as_bytes().is_empty() && site.as_bytes() != b"same-origin")
        {
            return Err(WebError::new(ErrorCode::Forbidden, "仅允许同源请求"));
        }
        if let Some(origin) = origin {
            let expected = router::request_origin(&parts.headers, &parts.uri, secure)
                .ok_or_else(|| WebError::new(ErrorCode::BadRequest, "请求的 Host 无效"))?;
            if !origin
                .to_str()
                .is_ok_and(|origin| origin.eq_ignore_ascii_case(&expected))
            {
                return Err(WebError::new(ErrorCode::Forbidden, "仅允许同源请求"));
            }
        }
        let content_type = router::single_header(&parts.headers, header::CONTENT_TYPE.as_str())
            .map_err(|_| WebError::new(ErrorCode::BadRequest, "写接口仅接受 application/json"))?;
        let media_type = content_type
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(|value| value.trim().to_ascii_lowercase());
        if !media_type.as_deref().is_some_and(|value| {
            value == "application/json"
                || plugins::accepts_upload(&parts, value)
                || backups::accepts_upload(&parts, value)
        }) {
            return Err(WebError::new(
                ErrorCode::BadRequest,
                "写接口仅接受 application/json；插件包与备份上传使用指定二进制类型",
            ));
        }
        let mut response = next.run(Request::from_parts(parts, body)).await;
        security_headers(&mut response);
        Ok(response)
    } else {
        let mut response = next.run(request).await;
        security_headers(&mut response);
        Ok(response)
    }
}

pub(super) fn security_headers(response: &mut Response) {
    for (name, value) in [
        ("cache-control", "no-store"),
        ("pragma", "no-cache"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
}

/// 统一装配领域相对路径；未知接口的错误不依赖被剥掉挂载前缀的 URI。
fn mount_api(api: Router<AppState>) -> Router<AppState> {
    Router::new()
        .route("/web/api/", any(missing_api))
        .nest("/web/api", api.fallback(missing_api))
}

async fn missing_api() -> WebError {
    WebError::new(ErrorCode::NotFound, "接口不存在")
}

fn missing_api_response() -> Response {
    WebError::new(ErrorCode::NotFound, "接口不存在").into_response()
}

/// 调用方已经按未解码的完整路径段确认请求属于 /web。
pub(crate) fn serve(request: &Request) -> Response {
    assets::serve(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, routing::get};
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn 相对领域接口只挂载在_web并保持_json兜底() {
        let directory = tempfile::tempdir().unwrap();
        let api = Router::new().route("/probe", get(|| async { "探针" }));
        let app: Router = mount_api(api).with_state(AppState::for_test(directory.path()).await);
        for (method, path) in [
            (Method::GET, "/web/api"),
            (Method::GET, "/web/api/"),
            (Method::POST, "/web/api/unknown"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                serde_json::json!({"error":{"code":"not_found","message":"接口不存在"}})
            );
        }
        let response = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri("/web/api/probe")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
            "探针"
        );
        let response = app
            .oneshot(
                http::Request::builder()
                    .uri("/probe")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
