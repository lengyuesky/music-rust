//! 真实服务进程经请求派生的 SDK HostClient 准备音频，交付响应只有不透明票据。

use axum::{Json, Router, extract::State, http::StatusCode, response::Response, routing::get};
use lxsc_plugin_sdk::{
    HostError, PluginContext, ServiceContext, deliver_audio, deliver_cover, run_service,
};
use lxsc_proto::{
    ErrorCode, ErrorResponse, Lyrics, PluginError,
    host::{
        CatalogLyricRequest, CoverPrepareRequest, PlaybackPrepareRequest, PlaybackPrepareResponse,
    },
};

type AppError = (StatusCode, Json<ErrorResponse>);

fn host_error(error: HostError) -> AppError {
    match error {
        HostError::Remote { status, error } => (status, Json(error.into())),
        _ => (
            StatusCode::BAD_GATEWAY,
            Json(PluginError::new(ErrorCode::Upstream, "H4 服务夹具无法调用宿主").into()),
        ),
    }
}

async fn prepare(
    State(ctx): State<PluginContext>,
    context: ServiceContext,
    Json(request): Json<PlaybackPrepareRequest>,
) -> Result<Json<PlaybackPrepareResponse>, AppError> {
    ctx.host()
        .for_request(&context.request_id)
        .playback_prepare(&request)
        .await
        .map(Json)
        .map_err(host_error)
}

async fn stream(
    State(ctx): State<PluginContext>,
    context: ServiceContext,
    Json(request): Json<PlaybackPrepareRequest>,
) -> Result<Response, AppError> {
    let prepared = ctx
        .host()
        .for_request(&context.request_id)
        .playback_prepare(&request)
        .await
        .map_err(host_error)?;
    deliver_audio(&prepared.ticket, Some("attachment; filename=fixture.mp3"))
        .map_err(|error| (StatusCode::BAD_GATEWAY, Json(error.into())))
}

async fn unbound(
    State(ctx): State<PluginContext>,
    Json(request): Json<PlaybackPrepareRequest>,
) -> Result<Json<PlaybackPrepareResponse>, AppError> {
    ctx.host()
        .playback_prepare(&request)
        .await
        .map(Json)
        .map_err(host_error)
}

async fn lyric(
    State(ctx): State<PluginContext>,
    context: ServiceContext,
    Json(request): Json<CatalogLyricRequest>,
) -> Result<Json<Lyrics>, AppError> {
    ctx.host()
        .for_request(&context.request_id)
        .catalog_lyric(&request)
        .await
        .map(Json)
        .map_err(host_error)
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

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    run_service(env!("CARGO_PKG_VERSION"), |ctx| {
        Router::new()
            .route("/rest/h4/prepare", get(prepare))
            .route("/rest/h4/stream", get(stream))
            .route("/rest/h4/unbound", get(unbound))
            .route("/rest/h4/lyric", get(lyric))
            .route("/rest/h4/cover", get(cover))
            .with_state(ctx)
    })
    .await
}
