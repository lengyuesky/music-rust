//! 专用于封面端到端测试的真实服务插件，不包含图片数据或宿主实现。

use axum::{Json, Router, extract::State, http::StatusCode, response::Response, routing::get};
use lxsc_plugin_sdk::{HostError, PluginContext, ServiceContext, deliver_cover, run_service};
use lxsc_proto::{ErrorCode, ErrorResponse, PluginError, host::CoverPrepareRequest};

type AppError = (StatusCode, Json<ErrorResponse>);

fn host_error(error: HostError) -> AppError {
    match error {
        HostError::Remote { status, error } => (status, Json(error.into())),
        _ => (
            StatusCode::BAD_GATEWAY,
            Json(PluginError::new(ErrorCode::Upstream, "封面示例插件无法调用宿主").into()),
        ),
    }
}

async fn cover(
    State(ctx): State<PluginContext>,
    context: ServiceContext,
    Json(request): Json<CoverPrepareRequest>,
) -> Result<Response, AppError> {
    let prepared = ctx
        .host()
        .for_request(&context.request_id)
        .cover_prepare(&request)
        .await
        .map_err(host_error)?;
    deliver_cover(&prepared.ticket).map_err(|error| (StatusCode::BAD_GATEWAY, Json(error.into())))
}

async fn without_context(
    State(ctx): State<PluginContext>,
    Json(request): Json<CoverPrepareRequest>,
) -> Result<Response, AppError> {
    let prepared = ctx
        .host()
        .cover_prepare(&request)
        .await
        .map_err(host_error)?;
    deliver_cover(&prepared.ticket).map_err(|error| (StatusCode::BAD_GATEWAY, Json(error.into())))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_service(env!("CARGO_PKG_VERSION"), |ctx| {
        Router::new()
            .route("/rest/cover", get(cover))
            .route("/rest/cover/unbound", get(without_context))
            .with_state(ctx)
    })
    .await
}
