//! 协议 8.8：按调用插件身份隔离的私有存储。

use axum::{Json, Router, extract::State, extract::rejection::JsonRejection, routing::post};
use lxsc_proto::{
    host::{
        Empty, StorageDeleteRequest, StorageGetRequest, StorageGetResponse, StorageListRequest,
        StorageListResponse, StoragePutRequest,
    },
    path::host as paths,
};

use crate::AppState;

use super::{ApiError, CallingPlugin, json};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(paths::STORAGE_GET, post(storage_get))
        .route(paths::STORAGE_PUT, post(storage_put))
        .route(paths::STORAGE_DELETE, post(storage_delete))
        .route(paths::STORAGE_LIST, post(storage_list))
}

async fn storage_get(
    State(state): State<AppState>,
    CallingPlugin(caller): CallingPlugin,
    request: Result<Json<StorageGetRequest>, JsonRejection>,
) -> Result<Json<StorageGetResponse>, ApiError> {
    Ok(Json(
        state.db.storage_get(&caller.id, json(request)?).await?,
    ))
}

async fn storage_put(
    State(state): State<AppState>,
    CallingPlugin(caller): CallingPlugin,
    request: Result<Json<StoragePutRequest>, JsonRejection>,
) -> Result<Json<Empty>, ApiError> {
    state.db.storage_put(&caller.id, json(request)?).await?;
    Ok(Json(Empty {}))
}

async fn storage_delete(
    State(state): State<AppState>,
    CallingPlugin(caller): CallingPlugin,
    request: Result<Json<StorageDeleteRequest>, JsonRejection>,
) -> Result<Json<Empty>, ApiError> {
    state.db.storage_delete(&caller.id, json(request)?).await?;
    Ok(Json(Empty {}))
}

async fn storage_list(
    State(state): State<AppState>,
    CallingPlugin(caller): CallingPlugin,
    request: Result<Json<StorageListRequest>, JsonRejection>,
) -> Result<Json<StorageListResponse>, ApiError> {
    Ok(Json(
        state.db.storage_list(&caller.id, json(request)?).await?,
    ))
}
