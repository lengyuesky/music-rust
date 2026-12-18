//! H2 升级夹具：从测试清单读取版本，真实握手/配置/停止均使用插件 SDK。

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use lxsc_plugin_sdk::{PluginContext, ServiceContext, run_service};
use lxsc_proto::{
    Manifest,
    host::{StorageGetRequest, StoragePutRequest},
};
use serde_json::json;

async fn echo(
    State(ctx): State<PluginContext>,
    context: ServiceContext,
) -> Json<serde_json::Value> {
    let settings = ctx.settings();
    Json(json!({
        "pid": std::process::id(), "mount": context.mount, "greeting": settings.get("greeting"),
        "credentialConfigured": settings.get("credential").and_then(|value| value.as_str()).is_some_and(|value| !value.is_empty()),
    }))
}
async fn storage_get(
    State(ctx): State<PluginContext>,
    Json(request): Json<StorageGetRequest>,
) -> Response {
    match ctx.host().storage_get(&request).await {
        Ok(response) => Json(response).into_response(),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}
async fn storage_put(
    State(ctx): State<PluginContext>,
    Json(request): Json<StoragePutRequest>,
) -> Response {
    match ctx.host().storage_put(&request).await {
        Ok(response) => Json(response).into_response(),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let manifest: Manifest = serde_json::from_slice(&std::fs::read("plugin.json")?)?;
    run_service(&manifest.version, |ctx| {
        Router::new()
            .route("/rest/storage/get", post(storage_get))
            .route("/rest/storage/put", post(storage_put))
            .fallback(echo)
            .with_state(ctx)
    })
    .await
}
