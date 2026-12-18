//! 独立服务夹具把受宿主登记的客户端请求经 host.sock 调 8.3，再原样流式回传，令牌从不回显。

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
use lxsc_proto::header as protocol_header;

#[derive(Clone)]
struct Forwarder {
    client: reqwest::Client,
    token: String,
}

async fn catalog(
    State(state): State<Forwarder>,
    Path(capability): Path<String>,
    context: ServiceContext,
    request: Request,
) -> Result<Response, StatusCode> {
    if ![
        "track",
        "tracks",
        "search/tracks",
        "search/artists",
        "search/albums",
        "artist",
        "artist/albums",
        "artist/tracks",
        "album",
        "boards",
        "board",
        "songlists",
        "songlist",
        "lyric",
        "lyric/find",
    ]
    .contains(&capability.as_str())
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let body = to_bytes(request.into_body(), 8 * 1024 * 1024)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let response = state
        .client
        .post(format!(
            "http://socket.invalid/v1/host/catalog/{capability}"
        ))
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
            .timeout(Duration::from_secs(20))
            .build()?,
        token,
    };
    run_service(env!("CARGO_PKG_VERSION"), move |_ctx| {
        Router::new()
            .route("/rest/catalog/{*capability}", post(catalog))
            .with_state(state)
    })
    .await
}
