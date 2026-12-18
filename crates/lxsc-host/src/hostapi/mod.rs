//! host.sock 上的插件能力入口、鉴权、上下文提取器与协议错误，不从 TCP 入口挂载。

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, FromRequestParts, OptionalFromRequestParts, Request, State,
        rejection::JsonRejection,
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use http::{HeaderMap, Method, StatusCode, header as h, request::Parts};
use lxsc_proto::{ErrorCode, ErrorResponse, PluginError, PluginKind, header, path::host as paths};

use crate::{
    AppState,
    db::StorageError,
    plugins::supervisor::Caller,
    router::{ClientRequest, single_header},
};

mod auth_users;
mod catalog;
mod cover;
mod info;
mod library;
mod playback;
mod reporting;
mod storage;

#[cfg(test)]
mod tests;

// 宿主能力接口只接收有界 JSON，预留给 5 MiB 封面数据的 base64 编码空间。
const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

type TokenResolver = dyn Fn(&str) -> Option<Caller> + Send + Sync;

/// 经宿主能力鉴权中间件确认的调用方，不从请求正文推断插件身份。
pub(crate) struct CallingPlugin(pub(crate) Arc<Caller>);

impl FromRequestParts<AppState> for CallingPlugin {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Arc<Caller>>()
            .cloned()
            .map(Self)
            .ok_or_else(ApiError::unauthorized)
    }
}

/// 当前调用关联的原始客户端请求；播放与封面准备必须使用必选提取器。
pub(crate) struct ClientRequestContext(pub(crate) Arc<ClientRequest>);

impl FromRequestParts<AppState> for ClientRequestContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Arc<ClientRequest>>()
            .cloned()
            .map(Self)
            .ok_or_else(ApiError::invalid_request_id)
    }
}

impl OptionalFromRequestParts<AppState> for ClientRequestContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Option<Self>, Self::Rejection> {
        // 没有关联的后台调用可正常进入认证等能力；无效请求 ID 已由中间件拒绝。
        Ok(parts
            .extensions
            .get::<Arc<ClientRequest>>()
            .cloned()
            .map(Self))
    }
}

pub(crate) fn router(state: AppState) -> Router {
    let supervisor = state.supervisor.clone();
    build(state, Arc::new(move |token| supervisor.authenticate(token)))
}

fn build(state: AppState, resolve: Arc<TokenResolver>) -> Router {
    Router::new()
        .merge(info::router())
        .merge(auth_users::router())
        .merge(catalog::router())
        .merge(library::router())
        .merge(reporting::router())
        .merge(playback::router())
        .merge(cover::router())
        .merge(storage::router())
        .fallback(|| async { ApiError::new(ErrorCode::NotFound, "宿主能力接口不存在") })
        .method_not_allowed_fallback(|| async {
            ApiError {
                status: StatusCode::METHOD_NOT_ALLOWED,
                error: PluginError::new(ErrorCode::BadRequest, "请求方法不匹配"),
            }
        })
        .layer(DefaultBodyLimit::max(MAX_JSON_BYTES))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            move |state: State<AppState>, request: Request, next: Next| {
                let resolve = resolve.clone();
                async move { require_caller(state, resolve, request, next).await }
            },
        ))
        .with_state(state)
}

async fn require_caller(
    State(state): State<AppState>,
    resolve: Arc<TokenResolver>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let token = bearer_token(request.headers()).ok_or_else(ApiError::unauthorized)?;
    let caller = resolve(token).ok_or_else(ApiError::unauthorized)?;
    let path = request.uri().path();
    if caller.kind != PluginKind::Service && !common_capability(path) {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            "该类插件不能调用此能力",
        ));
    }
    let needs_id = request.method() == Method::POST
        && matches!(path, paths::PLAYBACK_PREPARE | paths::COVER_PREPARE);
    let id = single_header(request.headers(), header::REQUEST_ID)
        .map_err(|_| ApiError::invalid_request_id())?;
    if let Some(value) = id {
        let context = value
            .to_str()
            .ok()
            .and_then(|id| state.requests.get(&caller.id, id))
            .ok_or_else(ApiError::invalid_request_id)?;
        tracing::debug!(plugin_id = %caller.id, request_id = %context.id, "处理关联到客户端请求的宿主能力调用");
        // 后续能力直接读入口保存的客户端信息，而不是取插件提交的转发头。
        request.extensions_mut().insert(context);
    } else if needs_id {
        return Err(ApiError::invalid_request_id());
    }
    request.extensions_mut().insert(Arc::new(caller));
    Ok(next.run(request).await)
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = single_header(headers, h::AUTHORIZATION.as_str())
        .ok()??
        .to_str()
        .ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && !token.bytes().any(|byte| byte.is_ascii_whitespace()))
    .then_some(token)
}

fn common_capability(path: &str) -> bool {
    matches!(
        path,
        paths::INFO
            | paths::SETTINGS
            | paths::STORAGE_GET
            | paths::STORAGE_PUT
            | paths::STORAGE_DELETE
            | paths::STORAGE_LIST
    )
}

pub(crate) fn json<T>(value: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    match value {
        Ok(Json(value)) => Ok(value),
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => Err(ApiError::new(
            ErrorCode::LimitExceeded,
            "宿主能力请求体超出上限",
        )),
        Err(_) => Err(ApiError::new(
            ErrorCode::BadRequest,
            "请求体必须符合接口的 JSON 格式",
        )),
    }
}

#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    error: PluginError,
}

impl ApiError {
    pub(crate) fn new(code: ErrorCode, message: &'static str) -> Self {
        let status =
            StatusCode::from_u16(code.http_status()).expect("协议错误码有有效的 HTTP 状态");
        Self {
            status,
            error: PluginError::new(code, message),
        }
    }

    pub(crate) fn unauthorized() -> Self {
        Self::new(ErrorCode::Unauthorized, "缺少有效的插件令牌")
    }

    pub(crate) fn invalid_request_id() -> Self {
        // 不让插件区分其他插件的请求 ID 和已过期或不存在的 ID。
        Self::new(ErrorCode::BadRequest, "请求标识未绑定到当前插件的活动请求")
    }

    pub(crate) fn database(error: anyhow::Error) -> Self {
        tracing::error!(%error, "宿主能力数据库操作失败");
        Self::new(ErrorCode::Internal, "宿主能力数据库操作失败")
    }
}

impl From<crate::auth::AuthError> for ApiError {
    fn from(error: crate::auth::AuthError) -> Self {
        let error = error.into_protocol();
        Self {
            status: StatusCode::from_u16(error.code.http_status())
                .expect("协议错误码有有效的 HTTP 状态"),
            error,
        }
    }
}

impl From<StorageError> for ApiError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::BadRequest(message) => Self::new(ErrorCode::BadRequest, message),
            StorageError::LimitExceeded(message) => Self::new(ErrorCode::LimitExceeded, message),
            StorageError::Internal(error) => Self::database(error),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let retry = self.error.retry_after_ms;
        let mut response = (self.status, Json(ErrorResponse::from(self.error))).into_response();
        if let Some(retry) = retry {
            response.headers_mut().insert(
                h::RETRY_AFTER,
                http::HeaderValue::from_str(&retry.div_ceil(1000).max(1).to_string())
                    .expect("重试秒数为整数"),
            );
        }
        if self.status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                h::WWW_AUTHENTICATE,
                http::HeaderValue::from_static("Bearer"),
            );
        }
        response
    }
}
