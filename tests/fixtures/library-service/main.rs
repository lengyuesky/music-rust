//! 真实服务插件只转发白名单宿主能力；所有 H5 请求均经 host.sock，令牌从不回显。

use std::{path::PathBuf, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{StatusCode, header},
    response::Response,
    routing::post,
};
use lxsc_plugin_sdk::{ServiceContext, run_service};
use lxsc_proto::{header as protocol_header, path::host as paths};

#[derive(Clone)]
struct Forwarder {
    client: reqwest::Client,
    token: String,
}

async fn forward(
    State(state): State<Forwarder>,
    Path(capability): Path<String>,
    context: ServiceContext,
    request: Request,
) -> Result<Response, StatusCode> {
    let path = format!("/v1/host/{capability}");
    if ![
        paths::LIBRARY_TRACKS,
        paths::LIBRARY_CONTAINS,
        paths::LIBRARY_SEARCH,
        paths::PLAYLISTS_LIST,
        paths::PLAYLISTS_GET,
        paths::PLAYLISTS_CREATE,
        paths::PLAYLISTS_UPDATE,
        paths::PLAYLISTS_TRACKS_REPLACE,
        paths::PLAYLISTS_TRACKS_ADD,
        paths::PLAYLISTS_TRACKS_REMOVE,
        paths::PLAYLISTS_DELETE,
        paths::PLAYLISTS_COVER_PUT,
        paths::STARS_SET,
        paths::STARS_LIST,
        paths::RATINGS_SET,
        paths::RATINGS_LIST,
        paths::QUEUE_GET,
        paths::QUEUE_PUT,
        paths::PLAYBACK_REPORT,
        paths::PLAYBACK_NOW_PLAYING,
        paths::HISTORY_RECENT,
        paths::HISTORY_FREQUENT,
        paths::CATALOG_TRACK,
    ]
    .contains(&path.as_str())
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let body = to_bytes(request.into_body(), 8 * 1024 * 1024)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let response = state
        .client
        .post(format!("http://socket.invalid{path}"))
        .bearer_auth(&state.token)
        .header(protocol_header::REQUEST_ID, &context.request_id)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let mut output = Response::builder().status(response.status());
    for name in [header::CONTENT_TYPE, header::CACHE_CONTROL] {
        if let Some(value) = response.headers().get(&name) {
            output = output.header(name, value);
        }
    }
    output
        .body(Body::from_stream(response.bytes_stream()))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let socket = PathBuf::from(std::env::var("LXSC_HOST_SOCKET")?);
    let token = std::env::var("LXSC_PLUGIN_TOKEN")?;
    let state = Forwarder {
        client: reqwest::Client::builder()
            .unix_socket(socket)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(50))
            .build()?,
        token,
    };
    run_service(env!("CARGO_PKG_VERSION"), move |_ctx| {
        Router::new()
            .route("/rest/h5/{*capability}", post(forward))
            .with_state(state)
    })
    .await
}
