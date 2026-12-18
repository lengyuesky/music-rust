//! 协议 8.2：凭据校验与不含口令的用户资料。

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    routing::post,
};
use lxsc_proto::{
    host::{AuthVerifyRequest, Empty, UserIdRequest, UserResponse, UsersListResponse},
    path::host as paths,
};

use crate::AppState;

use super::{ApiError, CallingPlugin, ClientRequestContext, json};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(paths::AUTH_VERIFY, post(auth_verify))
        .route(paths::USERS_GET, post(users_get))
        .route(paths::USERS_LIST, post(users_list))
}

async fn auth_verify(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    context: Option<ClientRequestContext>,
    body: Result<Json<AuthVerifyRequest>, JsonRejection>,
) -> Result<Json<UserResponse>, ApiError> {
    let request = json(body)?;
    let address = context.map(|context| context.0.client_ip);
    let user = state.auth.verify(&request, address).await?;
    Ok(Json(UserResponse { user }))
}

async fn users_get(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    body: Result<Json<UserIdRequest>, JsonRejection>,
) -> Result<Json<UserResponse>, ApiError> {
    let request = json(body)?;
    let user = state.auth.user(request.user_id).await?;
    Ok(Json(UserResponse { user }))
}

async fn users_list(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    body: Result<Json<Empty>, JsonRejection>,
) -> Result<Json<UsersListResponse>, ApiError> {
    json(body)?;
    let items = state.db.list_users().await.map_err(ApiError::database)?;
    Ok(Json(UsersListResponse { items }))
}
