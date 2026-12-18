use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use lxsc_plugin_sdk::{
    HostError, PluginContext, ServiceContext, deliver_audio, deliver_cover, run_service,
};
use lxsc_proto::{
    ErrorCode, ErrorResponse, PluginError, header,
    host::{StorageGetRequest, StoragePutRequest},
};
use serde_json::json;

type AppError = (StatusCode, Json<ErrorResponse>);

fn plugin_error(error: PluginError) -> AppError {
    (
        StatusCode::from_u16(error.code.http_status()).unwrap(),
        Json(error.into()),
    )
}

fn host_error(error: HostError) -> AppError {
    match error {
        HostError::Remote { status, error } => (status, Json(error.into())),
        _ => plugin_error(PluginError::new(
            ErrorCode::Upstream,
            "示例插件无法调用宿主",
        )),
    }
}

async fn get_storage(
    State(ctx): State<PluginContext>,
    request: ServiceContext,
    Json(keys): Json<StorageGetRequest>,
) -> Result<impl IntoResponse, AppError> {
    ctx.host()
        .for_request(&request.request_id)
        .storage_get(&keys)
        .await
        .map(Json)
        .map_err(host_error)
}

async fn put_storage(
    State(ctx): State<PluginContext>,
    request: ServiceContext,
    Json(items): Json<StoragePutRequest>,
) -> Result<impl IntoResponse, AppError> {
    ctx.host()
        .for_request(&request.request_id)
        .storage_put(&items)
        .await
        .map(Json)
        .map_err(host_error)
}

async fn deliver(Path(kind): Path<String>) -> Result<Response, AppError> {
    // 此示例只演示交付响应的形状，不签发真实票据，也不传输媒体。
    match kind.as_str() {
        "audio" => deliver_audio(
            "fixture-ticket",
            Some("attachment; filename*=UTF-8''sample.mp3"),
        ),
        "cover" => deliver_cover("fixture-ticket"),
        _ => Err(PluginError::new(ErrorCode::NotFound, "未知的交付类型")),
    }
    .map_err(plugin_error)
}

async fn echo(
    State(ctx): State<PluginContext>,
    context: ServiceContext,
    request: Request,
) -> Result<impl IntoResponse, StatusCode> {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 64 * 1024)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let header_value = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let settings = ctx.settings();
    let internal_header_leaked = parts.headers.keys().any(|name| {
        let name = name.as_str();
        matches!(
            name,
            "forwarded" | "x-real-ip" | "x-lxsc-fixture" | header::TOKEN
        ) || name.starts_with("x-forwarded-")
    });
    Ok((
        [("x-fixture", "kept"), ("x-lxsc-fixture", "private")],
        Json(json!({
            "pid": std::process::id(),
            "uri": parts.uri.path_and_query().map(|value| value.as_str()),
            "method": parts.method.as_str(),
            "mount": context.mount,
            "origin": context.origin,
            "clientIp": context.client_ip.to_string(),
            "secure": context.secure,
            "requestId": context.request_id,
            "authorization": header_value(header::AUTHORIZATION),
            "customHeader": header_value("x-fixture"),
            "greeting": settings.get("greeting"),
            "internalHeaderLeaked": internal_header_leaked,
            "body": String::from_utf8_lossy(&body),
        })),
    ))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_service(env!("CARGO_PKG_VERSION"), |ctx| {
        Router::new()
            .route("/rest/storage/get", post(get_storage))
            .route("/rest/storage/put", post(put_storage))
            .route("/rest/deliver/{kind}", get(deliver))
            .fallback(echo)
            .with_state(ctx)
    })
    .await
}
