//! 官方飞牛音乐服务插件。资源映射不是授权，客户端凭据只用于宿主认证。

mod auth;
mod common;
mod cover;
mod ids;
mod library;
mod lyrics;
mod media;
mod search;
mod state;
mod writes;

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::Response,
};
use lxsc_plugin_sdk::{HostClient, ServiceContext};
use serde_json::json;

use common::{Call, FnError, FnResult, success};
use state::App;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 与 Go 版 server.go 一一对应；路径始终是宿主剥离挂载段后的根相对路径。
/// GET 默认不隐式开放 HEAD，只有媒体流、下载和播放清单显式允许 HEAD。
pub const ENDPOINTS: &[(&str, &str)] = &[
    ("GET", "/trimcon"),
    ("GET", "/music/api/v1/initialization/state"),
    ("GET", "/music/api/v1/sys/config"),
    ("POST", "/music/api/v1/user/password-login"),
    ("GET", "/music/api/v1/user/me"),
    ("GET", "/music/api/v1/sys/info"),
    ("GET", "/music/api/v1/settings/server"),
    ("POST", "/music/api/v1/user/logout"),
    ("GET", "/music/api/v1/shared-library/list"),
    ("GET", "/music/api/v1/task/list"),
    ("GET", "/music/api/v1/genre/list"),
    ("GET", "/music/api/v1/playlist/list"),
    ("GET", "/music/api/v1/playlist/detail"),
    ("GET", "/music/api/v1/playlist/batch-detail"),
    ("POST", "/music/api/v1/playlist/create"),
    ("POST", "/music/api/v1/playlist/edit"),
    ("POST", "/music/api/v1/playlist/delete"),
    ("POST", "/music/api/v1/playlist/add-track"),
    ("POST", "/music/api/v1/playlist/remove-track"),
    ("GET", "/music/api/v1/track/playlist-detail/list"),
    ("GET", "/music/api/v1/track/list"),
    ("GET", "/music/api/v1/track/metadata"),
    ("GET", "/music/api/v1/track/audio-info"),
    ("GET", "/music/api/v1/favorite-track/list"),
    ("POST", "/music/api/v1/favorite-track/create"),
    ("POST", "/music/api/v1/favorite-track/delete"),
    ("GET", "/music/api/v1/play-history/list"),
    ("GET", "/music/api/v1/album/list"),
    ("GET", "/music/api/v1/artist/list"),
    ("GET", "/music/api/v1/album/detail"),
    ("GET", "/music/api/v1/artist/detail"),
    ("GET", "/music/api/v1/track/album-detail/list"),
    ("GET", "/music/api/v1/track/artist-detail/list"),
    ("GET", "/music/api/v1/album/artist-detail/list"),
    ("GET", "/music/api/v1/search/track"),
    ("GET", "/music/api/v1/search/album"),
    ("GET", "/music/api/v1/search/artist"),
    ("GET", "/music/api/v1/search/playlist"),
    ("GET", "/music/api/v1/search/suggest"),
    ("GET", "/music/api/v1/lyric/list"),
    ("POST", "/music/api/v1/event/report"),
    ("GET|HEAD", "/music/api/v1/track/stream"),
    ("GET|HEAD", "/music/api/v1/track/stream/{guid}"),
    ("GET|HEAD", "/music/api/v1/download/track"),
    ("GET", "/music/api/v1/download/track/detail"),
    ("GET", "/music/static/cover"),
    ("GET", "/music/api/v1/static/cover"),
    ("POST", "/music/api/v1/static/cover/playlist"),
    ("GET|POST", "/music/api/v1/track/transcode"),
    ("POST", "/music/api/v1/track/transcode/heartbeat"),
    ("POST", "/music/api/v1/track/transcode/quit"),
    ("GET|HEAD", "/music/api/v1/track/hls/{guid}/preset.m3u8"),
    ("POST", "/music/api/v1/download/track/transcode/prepare"),
    ("GET", "/music/api/v1/download/track/transcode/status"),
    ("GET", "/music/api/v1/download/track/transcode/file"),
    ("POST", "/music/api/v1/download/track/transcode/delete"),
];

pub fn router(host: HostClient) -> Router {
    Router::new()
        .fallback(handle)
        .with_state(Arc::new(App::new(host)))
}

fn route_path(path: &str) -> Option<&'static str> {
    ENDPOINTS.iter().find_map(|(_, candidate)| {
        if *candidate == path {
            return Some(*candidate);
        }
        let (prefix, suffix) = candidate.split_once("{guid}")?;
        let guid = path.strip_prefix(prefix)?.strip_suffix(suffix)?;
        (!guid.is_empty() && !guid.contains('/')).then_some(*candidate)
    })
}

async fn handle(State(app): State<Arc<App>>, request: Request) -> Response {
    let method = request.method().clone();
    let binary = request.uri().path() == "/music/api/v1/download/track";
    let result = tokio::time::timeout(Duration::from_secs(29), dispatch(app, request)).await;
    let mut response = match result {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => error.response(binary),
        Err(_) => FnError::new(StatusCode::GATEWAY_TIMEOUT, "宿主调用超时").response(binary),
    };
    common::protect(&mut response);
    if method == Method::HEAD {
        // 即使 HEAD 失败也不输出 JSON；媒体交付指令的正文原本就为空。
        *response.body_mut() = Body::empty();
    }
    response
}

async fn dispatch(app: Arc<App>, request: Request) -> FnResult<Response> {
    let path = route_path(request.uri().path())
        .ok_or_else(|| FnError::new(StatusCode::NOT_FOUND, "未实现的飞牛音乐接口"))?;
    let methods = ENDPOINTS
        .iter()
        .find(|(_, route)| *route == path)
        .unwrap()
        .0;
    if !methods
        .split('|')
        .any(|method| method == request.method().as_str())
    {
        return Err(FnError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "不支持的请求方法",
        ));
    }
    let context = request
        .extensions()
        .get::<ServiceContext>()
        .cloned()
        .ok_or_else(|| FnError::new(StatusCode::BAD_REQUEST, "缺少宿主转发上下文"))?;
    let host = app.host.for_request(&context.request_id);
    let (parts, body) = request.into_parts();
    let mut call = Call::new(app, host, context, parts);
    let public = matches!(
        path,
        "/trimcon"
            | "/music/api/v1/initialization/state"
            | "/music/api/v1/sys/config"
            | "/music/api/v1/user/password-login"
    );
    if !public {
        auth::authenticate(&mut call).await?;
    }
    if call.method == Method::POST {
        call.allow_write()?;
        let limit = if path == "/music/api/v1/static/cover/playlist" {
            5 * 1024 * 1024 + 64 * 1024
        } else if path.contains("playlist/") {
            128 * 1024
        } else {
            64 * 1024
        };
        call.body = to_bytes(body, limit)
            .await
            .map_err(|_| FnError::bad_request("请求体无效或超过大小上限"))?;
    }
    match path {
        "/trimcon" => {
            let info = call.host.info().await?;
            info.validate()
                .map_err(|_| FnError::upstream("宿主服务器标识无效"))?;
            let mut response = Response::new(Body::from(info.server_id));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                "text/plain; charset=utf-8".parse().unwrap(),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
            Ok(response)
        }
        "/music/api/v1/initialization/state" => Ok(success(json!({"initialized":true}))),
        "/music/api/v1/sys/config" | "/music/api/v1/sys/info" => {
            let info = call.host.info().await?;
            Ok(success(
                json!({"serverGUID":info.server_id,"serverName":info.server_name,
                "serverVersion":"0.1.0","mediasrvVersion":"0.1.0","nasOAuth":false,"lxscVersion":info.version}),
            ))
        }
        "/music/api/v1/settings/server" => {
            let info = call.host.info().await?;
            Ok(success(json!({"name":info.server_name,"lang":"zh-CN"})))
        }
        "/music/api/v1/user/password-login" => auth::login(&call).await,
        "/music/api/v1/user/me" => Ok(success(auth::user_view(call.user()))),
        "/music/api/v1/user/logout" => auth::logout(&call),
        "/music/api/v1/shared-library/list" => Ok(success(json!({"list":[{
            "guid":ids::identifier("library", &call.user().id.to_string()),"name":"在线音乐库",
            "path":"","metadataPreference":"","autoDownloadLyric":false,"contentLastChangedAt":0}],"total":1}))),
        "/music/api/v1/task/list" | "/music/api/v1/genre/list" => {
            Ok(success(json!({"list":[],"total":0,"sort":""})))
        }
        "/music/api/v1/playlist/list" => library::playlists(&call).await,
        "/music/api/v1/playlist/detail" => library::playlist_detail(&call).await,
        "/music/api/v1/playlist/batch-detail" => library::playlist_batch(&call).await,
        "/music/api/v1/track/playlist-detail/list" => library::playlist_tracks(&call).await,
        "/music/api/v1/playlist/create" => writes::create_playlist(&call).await,
        "/music/api/v1/playlist/edit" => writes::edit_playlist(&call).await,
        "/music/api/v1/playlist/delete" => writes::delete_playlist(&call).await,
        "/music/api/v1/playlist/add-track" => writes::playlist_tracks(&call, true).await,
        "/music/api/v1/playlist/remove-track" => writes::playlist_tracks(&call, false).await,
        "/music/api/v1/track/list"
        | "/music/api/v1/track/album-detail/list"
        | "/music/api/v1/track/artist-detail/list" => library::tracks(&call).await,
        "/music/api/v1/track/metadata" | "/music/api/v1/track/audio-info" => {
            library::metadata(&call, false).await
        }
        "/music/api/v1/download/track/detail" => library::metadata(&call, true).await,
        "/music/api/v1/favorite-track/list" => library::favorites(&call).await,
        "/music/api/v1/favorite-track/create" => writes::favorite(&call, true).await,
        "/music/api/v1/favorite-track/delete" => writes::favorite(&call, false).await,
        "/music/api/v1/play-history/list" => library::history(&call).await,
        "/music/api/v1/album/list" | "/music/api/v1/album/artist-detail/list" => {
            library::groups(&call, "album").await
        }
        "/music/api/v1/artist/list" => library::groups(&call, "artist").await,
        "/music/api/v1/album/detail" => library::group_detail(&call, "album").await,
        "/music/api/v1/artist/detail" => library::group_detail(&call, "artist").await,
        "/music/api/v1/search/track" => search::page(&call, "track").await,
        "/music/api/v1/search/album" => search::page(&call, "album").await,
        "/music/api/v1/search/artist" => search::page(&call, "artist").await,
        "/music/api/v1/search/playlist" => search::page(&call, "playlist").await,
        "/music/api/v1/search/suggest" => search::suggest(&call).await,
        "/music/api/v1/lyric/list" => lyrics::list(&call).await,
        "/music/api/v1/event/report" => media::events(&call).await,
        "/music/api/v1/track/stream" | "/music/api/v1/track/stream/{guid}" => {
            media::stream(&call).await
        }
        "/music/api/v1/download/track" => media::download(&call).await,
        "/music/static/cover" | "/music/api/v1/static/cover" => cover::get(&call).await,
        "/music/api/v1/static/cover/playlist" => cover::upload(&call).await,
        "/music/api/v1/track/transcode" => media::original(&call, false).await,
        "/music/api/v1/track/transcode/heartbeat" | "/music/api/v1/track/transcode/quit" => {
            media::original(&call, true).await
        }
        "/music/api/v1/track/hls/{guid}/preset.m3u8" => media::playlist(&call).await,
        "/music/api/v1/download/track/transcode/delete" => media::delete_download(&call),
        _ => Err(FnError::new(
            StatusCode::NOT_IMPLEMENTED,
            "本服务不支持音频转码下载",
        )),
    }
}
