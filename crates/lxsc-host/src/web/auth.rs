//! Cookie 登录、登出、当前用户与自己的口令变更。

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use lxsc_proto::{
    Empty, ErrorCode,
    host::{AuthVerifyRequest, User},
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    auth::{AuthError, COOKIE_NAME, SESSION_SECONDS},
};

use super::{
    LoggedInUser, WebError,
    extract::{WebContext, WebJson, session_cookie},
};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/auth/login",
            post(login).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route("/auth/logout", post(logout))
        .route("/auth/me", get(me))
        .route(
            "/auth/password",
            put(change_password).layer(DefaultBodyLimit::max(16 * 1024)),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    username: String,
    password: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionResponse {
    user: User,
    default_public: bool,
}

async fn login(
    State(state): State<AppState>,
    context: WebContext,
    WebJson(body): WebJson<Login>,
) -> Result<Response, WebError> {
    if context.has_query {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "登录凭据只能通过 JSON 正文提交",
        ));
    }
    let user = state
        .auth
        .verify(
            &AuthVerifyRequest::Password {
                username: body.username,
                password: body.password,
            },
            context.address,
        )
        .await?;
    let token = state.auth.start_session(&user);
    let mut response = Json(SessionResponse {
        user,
        default_public: state.settings.snapshot().public_playlists,
    })
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie_header(&token, context.secure),
    );
    Ok(response)
}

/// 登出是幂等的；即使会话已过期，也清除浏览器 Cookie，但仍受全局 CSRF 防护。
async fn logout(
    State(state): State<AppState>,
    context: WebContext,
    headers: HeaderMap,
    WebJson(_body): WebJson<Empty>,
) -> Result<Response, WebError> {
    if let Some(token) = session_cookie(&headers)? {
        state.auth.end_session(&token);
    }
    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie_header("", context.secure),
    );
    Ok(response)
}

async fn me(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
) -> Json<SessionResponse> {
    Json(SessionResponse {
        user,
        default_public: state.settings.snapshot().public_playlists,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PasswordChange {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    context: WebContext,
    WebJson(body): WebJson<PasswordChange>,
) -> Result<Response, WebError> {
    if context.has_query {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "口令只能通过 JSON 正文提交",
        ));
    }
    state
        .auth
        .change_password(
            &user,
            &body.current_password,
            &body.new_password,
            context.address,
        )
        .await
        .map_err(|error| {
            if matches!(error, AuthError::WrongCredentials) {
                WebError::with_status(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::WrongCredentials,
                    "当前口令错误",
                )
            } else {
                error.into()
            }
        })?;
    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie_header("", context.secure),
    );
    Ok(response)
}

pub(super) fn session_cookie_header(token: &str, secure: bool) -> HeaderValue {
    let age = if token.is_empty() { 0 } else { SESSION_SECONDS };
    let mut value = HeaderValue::from_str(&format!(
        "{COOKIE_NAME}={token}; Path=/; Max-Age={age}; HttpOnly; SameSite=Lax{}",
        if secure { "; Secure" } else { "" }
    ))
    .expect("会话令牌是安全的十六进制串");
    value.set_sensitive(true);
    value
}
