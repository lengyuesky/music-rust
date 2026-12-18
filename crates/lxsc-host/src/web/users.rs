//! 管理员维护用户资料；每个登录用户只管理自己的 API key。

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    response::{IntoResponse, Response},
    routing::{delete, get, put},
};
use http::header;
use lxsc_proto::{
    ErrorCode, Quality,
    host::{User, UserResponse},
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    db::{ApiKeyView, UserPatch},
};

use super::{
    AdminUser, LoggedInUser, WebError,
    auth::session_cookie_header,
    extract::{PageQuery, PageResponse, PositiveId, WebContext, WebJson},
};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/users", get(list).post(create))
        .route("/users/{id}", put(update).delete(remove))
        .route(
            "/users/{id}/password",
            put(reset_password).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/users/me/api-keys", get(list_keys).post(create_key))
        .route("/users/me/api-keys/{keyId}", delete(remove_key))
}

async fn list(
    State(state): State<AppState>,
    _admin: AdminUser,
    page: PageQuery,
) -> Result<Json<PageResponse<User>>, WebError> {
    let (items, total) = state
        .db
        .users_page(page.limit, page.offset())
        .await
        .map_err(WebError::database)?;
    Ok(Json(page.response(items, total)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateUser {
    name: String,
    password: String,
    #[serde(default)]
    is_admin: bool,
    quality: Option<Quality>,
}

async fn create(
    State(state): State<AppState>,
    _admin: AdminUser,
    WebJson(body): WebJson<CreateUser>,
) -> Result<(http::StatusCode, Json<UserResponse>), WebError> {
    let quality = body
        .quality
        .unwrap_or(state.settings.snapshot().default_quality);
    let user = state
        .auth
        .create_user(body.name, body.password, body.is_admin, quality)
        .await?;
    Ok((http::StatusCode::CREATED, Json(UserResponse { user })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateUser {
    name: Option<String>,
    quality: Option<Quality>,
    is_admin: Option<bool>,
}

async fn update(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    PositiveId(id): PositiveId,
    WebJson(body): WebJson<UpdateUser>,
) -> Result<Json<UserResponse>, WebError> {
    if me.id == id && body.is_admin == Some(false) {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "不能取消自己的管理员权限",
        ));
    }
    let user = state
        .auth
        .update_user(
            id,
            UserPatch {
                name: body.name,
                quality: body.quality,
                is_admin: body.is_admin,
            },
        )
        .await?;
    Ok(Json(UserResponse { user }))
}

async fn remove(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    PositiveId(id): PositiveId,
) -> Result<Json<serde_json::Value>, WebError> {
    if me.id == id {
        return Err(WebError::new(ErrorCode::BadRequest, "不能删除自己"));
    }
    state.auth.delete_user(id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetPassword {
    password: String,
}

async fn reset_password(
    State(state): State<AppState>,
    AdminUser(me): AdminUser,
    PositiveId(id): PositiveId,
    context: WebContext,
    WebJson(body): WebJson<ResetPassword>,
) -> Result<Response, WebError> {
    if context.has_query {
        return Err(WebError::new(
            ErrorCode::BadRequest,
            "口令只能通过 JSON 正文提交",
        ));
    }
    state.auth.reset_password(id, &body.password).await?;
    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    if me.id == id {
        response.headers_mut().insert(
            header::SET_COOKIE,
            session_cookie_header("", context.secure),
        );
    }
    Ok(response)
}

async fn list_keys(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    page: PageQuery,
) -> Result<Json<PageResponse<ApiKeyView>>, WebError> {
    let (items, total) = state
        .db
        .api_keys_page(user.id, page.limit, page.offset())
        .await
        .map_err(WebError::database)?;
    Ok(Json(page.response(items, total)))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CreateKey {
    label: String,
    days: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreatedKey {
    key: ApiKeyView,
    api_key: String,
}

async fn create_key(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(body): WebJson<CreateKey>,
) -> Result<(http::StatusCode, Json<CreatedKey>), WebError> {
    let (key, api_key) = state
        .auth
        .create_api_key(user.id, &body.label, body.days)
        .await?;
    Ok((http::StatusCode::CREATED, Json(CreatedKey { key, api_key })))
}

async fn remove_key(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    PositiveId(id): PositiveId,
) -> Result<Json<serde_json::Value>, WebError> {
    state.auth.delete_api_key(user.id, id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}
