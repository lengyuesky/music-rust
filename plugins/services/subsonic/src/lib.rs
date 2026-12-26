//! 官方 Subsonic / OpenSubsonic 服务适配器，业务数据与权限均由宿主维护。

mod catalog;
mod ids;
mod library;
mod lyrics;
mod media;
mod objects;
mod params;
mod response;
mod search;
mod system;

use std::{collections::HashMap, time::Duration};

use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::Response,
};
use lxsc_plugin_sdk::{HostClient, ServiceContext};
use lxsc_proto::{Track, host::*};
use tokio::time::timeout;

use ids::IdMap;
use params::Params;
use response::{ApiError, ApiResult, Format, Payload};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 路由仅接受 SDK 已验证的 ServiceContext。测试也必须显式提供该上下文。
pub fn router(host: HostClient) -> Router {
    Router::new().fallback(dispatch).with_state(host)
}

pub(crate) struct RequestContext {
    host: HostClient,
    user: User,
    params: Params,
    service: ServiceContext,
    method: Method,
    ids: IdMap,
    settings: Option<SettingsResponse>,
    stars: Option<Vec<StarListItem>>,
    ratings: HashMap<String, u8>,
    library: Option<Vec<Track>>,
}

impl RequestContext {
    pub fn user_id(&self) -> UserIdRequest {
        UserIdRequest {
            user_id: self.user.id,
        }
    }

    pub async fn settings(&mut self) -> ApiResult<SettingsResponse> {
        if self.settings.is_none() {
            self.settings = Some(self.host.settings().await?);
        }
        Ok(self.settings.as_ref().expect("设置已经加载").clone())
    }

    pub async fn stars(&mut self) -> ApiResult<Vec<StarListItem>> {
        if self.stars.is_none() {
            self.stars = Some(
                self.host
                    .stars_list(&StarsListRequest {
                        user_id: self.user.id,
                        kind: None,
                    })
                    .await?
                    .items,
            );
        }
        Ok(self.stars.as_ref().expect("收藏已经加载").clone())
    }

    pub async fn decorations(&mut self) -> ApiResult<()> {
        if self.stars.is_none() {
            self.stars = Some(
                match self
                    .host
                    .stars_list(&StarsListRequest {
                        user_id: self.user.id,
                        kind: None,
                    })
                    .await
                {
                    Ok(response) => response.items,
                    // 收藏与评分只是元数据的可选修饰，H5 尚未就绪时不能阻断已可用的 8.3 搜索。
                    Err(lxsc_plugin_sdk::HostError::Remote { error, .. })
                        if error.code == lxsc_proto::ErrorCode::Unsupported =>
                    {
                        Vec::new()
                    }
                    Err(error) => return Err(error.into()),
                },
            );
        }
        self.ratings = match self.host.ratings_list(&self.user_id()).await {
            Ok(response) => response
                .items
                .into_iter()
                .map(|item| (item.track_id, item.rating))
                .collect(),
            Err(lxsc_plugin_sdk::HostError::Remote { error, .. })
                if error.code == lxsc_proto::ErrorCode::Unsupported =>
            {
                HashMap::new()
            }
            Err(error) => return Err(error.into()),
        };
        Ok(())
    }

    pub async fn library(&mut self) -> ApiResult<Vec<Track>> {
        if self.library.is_none() {
            let ids = self.host.library_tracks(&self.user_id()).await?.ids;
            self.library = Some(self.tracks(ids).await?);
        }
        Ok(self.library.as_ref().expect("资料库已经加载").clone())
    }

    pub async fn tracks(&self, ids: Vec<String>) -> ApiResult<Vec<Track>> {
        let mut output = Vec::new();
        for batch in ids.chunks(2_000) {
            output.extend(
                self.host
                    .catalog_tracks(&CatalogTracksRequest {
                        ids: batch.to_vec(),
                    })
                    .await?
                    .items,
            );
        }
        Ok(output)
    }

    pub async fn track(&self, id: &str, local_only: Option<bool>) -> ApiResult<Track> {
        Ok(self
            .host
            .catalog_track(&CatalogTrackRequest {
                id: id.into(),
                local_only,
            })
            .await?
            .track)
    }

    pub fn client(&self) -> ApiResult<String> {
        let client = self.params.get("c");
        if client.len() > 200 {
            return Err(ApiError::invalid("客户端名称不能超过 200 字节"));
        }
        Ok(if client.is_empty() {
            "未知客户端".into()
        } else {
            client.into()
        })
    }

    pub fn cover_url(&self, id: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("id", id)
            .finish();
        format!(
            "{}{}/rest/getCoverArt.view?{query}",
            self.service.origin, self.service.mount
        )
    }
}

async fn authenticate(host: &HostClient, params: &Params) -> ApiResult<User> {
    let api_key = params.get("apiKey");
    let request = if !api_key.is_empty() {
        if ["u", "p", "t", "s"]
            .iter()
            .any(|key| !params.get(key).is_empty())
        {
            return Err(ApiError::new(43, "不能同时使用 API 密钥和其他认证方式"));
        }
        AuthVerifyRequest::ApiKey {
            api_key: api_key.into(),
        }
    } else {
        let username = params.require("u")?;
        if !params.get("t").is_empty() || !params.get("s").is_empty() {
            AuthVerifyRequest::SubsonicToken {
                username,
                token: params.require("t")?.to_ascii_lowercase(),
                salt: params.require("s")?,
            }
        } else {
            let mut password = params.require("p")?;
            if let Some(encoded) = password.strip_prefix("enc:") {
                password = hex::decode(encoded)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .ok_or_else(ApiError::credentials)?;
            }
            AuthVerifyRequest::Password { username, password }
        }
    };
    Ok(host.auth_verify(&request).await?.user)
}

async fn dispatch(
    State(host): State<HostClient>,
    service: ServiceContext,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let method = parts.method;
    let path = parts
        .uri
        .path()
        .strip_prefix("/rest/")
        .filter(|path| !path.is_empty() && !path.contains('/'))
        .unwrap_or("");
    let endpoint = path.strip_suffix(".view").unwrap_or(path).to_owned();
    if method != Method::GET
        && method != Method::POST
        && !(method == Method::HEAD
            && matches!(endpoint.as_str(), "stream" | "download" | "getCoverArt"))
    {
        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, POST"));
        return response;
    }
    let mut params = Params::new(parts.uri.query().unwrap_or_default());
    if method == Method::POST {
        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if content_type.split(';').next().is_some_and(|value| {
            value
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        }) {
            match to_bytes(body, 16 * 1024 * 1024)
                .await
                .ok()
                .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
            {
                Some(form) => params.with_form(&form),
                None => {
                    return Format::parse(&params).unwrap_or(Format::Json).response(
                        env!("CARGO_PKG_VERSION"),
                        &method,
                        Err(ApiError::invalid("表单过大或不是 UTF-8")),
                    );
                }
            }
        }
    }
    let format = match Format::parse(&params) {
        Ok(format) => format,
        // 非法 callback 永不回显到 JavaScript，固定使用 JSON 协议错误。
        Err(error) => return Format::Json.response(env!("CARGO_PKG_VERSION"), &method, Err(error)),
    };
    let request_id = service.request_id.clone();
    if request_id.is_empty() {
        return format.response(
            env!("CARGO_PKG_VERSION"),
            &method,
            Err(ApiError::invalid("缺少宿主请求标识")),
        );
    }
    // 唯一的宿主客户端派生位置；所有分支（包括认证、基本信息和私有存储）都使用此句柄。
    let host = host.for_request(&request_id);
    let deadline = parts
        .headers
        .get(lxsc_proto::header::DEADLINE_MS)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(29_000)
        .min(29_000);
    let output = timeout(
        Duration::from_millis(deadline),
        serve(host, service, params, &endpoint, &method, &format),
    )
    .await;
    let mut response = match output {
        Ok(response) => response,
        Err(_) => {
            let mut error = ApiError::new(0, "请求超时，请稍后重试");
            error.status = StatusCode::GATEWAY_TIMEOUT;
            format.response(env!("CARGO_PKG_VERSION"), &method, Err(error))
        }
    };
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", value);
    }
    response
}

async fn serve(
    host: HostClient,
    service: ServiceContext,
    params: Params,
    endpoint: &str,
    method: &Method,
    format: &Format,
) -> Response {
    if !ENDPOINTS.contains(&endpoint) {
        return format.response(
            env!("CARGO_PKG_VERSION"),
            method,
            Err(ApiError::new(0, "不支持此 Subsonic 方法")),
        );
    }
    let anonymous_ping = endpoint == "ping"
        && !["u", "p", "t", "s", "apiKey"]
            .iter()
            .any(|key| params.has(key));
    let user = if anonymous_ping {
        None
    } else {
        match authenticate(&host, &params).await {
            Ok(user) => Some(user),
            Err(error) => return format.response(env!("CARGO_PKG_VERSION"), method, Err(error)),
        }
    };
    let version = match host.info().await {
        Ok(info) => info.version,
        Err(error) => return format.response(env!("CARGO_PKG_VERSION"), method, Err(error.into())),
    };
    let Some(user) = user else {
        return format.response(&version, method, Ok(Payload::empty()));
    };
    let mut ctx = RequestContext {
        host,
        user,
        params,
        service,
        method: method.clone(),
        ids: IdMap::default(),
        settings: None,
        stars: None,
        ratings: HashMap::new(),
        library: None,
    };
    let result = async {
        if matches!(endpoint, "getStarred" | "getStarred2") {
            ctx.stars().await?;
        }
        if !matches!(
            endpoint,
            "ping"
                | "getLicense"
                | "getOpenSubsonicExtensions"
                | "tokenInfo"
                | "getUser"
                | "getUsers"
                | "getMusicFolders"
                | "getScanStatus"
                | "startScan"
                | "getBookmarks"
                | "getInternetRadioStations"
                | "getPodcasts"
                | "getNewestPodcasts"
                | "getShares"
                | "getVideos"
                | "getAvatar"
                | "stream"
                | "download"
                | "getCoverArt"
                | "getLyrics"
                | "getLyricsBySongId"
                | "createPlaylist"
                | "updatePlaylist"
                | "deletePlaylist"
                | "star"
                | "unstar"
                | "setRating"
                | "savePlayQueue"
                | "scrobble"
        ) {
            ctx.decorations().await?;
        }
        if matches!(endpoint, "stream" | "download" | "getCoverArt") {
            return media::handle(&mut ctx, endpoint).await;
        }
        let payload = match endpoint {
            "getLyrics" | "getLyricsBySongId" => lyrics::handle(&mut ctx, endpoint).await?,
            "getPlaylists" | "getPlaylist" | "createPlaylist" | "updatePlaylist"
            | "deletePlaylist" | "star" | "unstar" | "getStarred" | "getStarred2" | "setRating"
            | "getPlayQueue" | "savePlayQueue" | "scrobble" | "getNowPlaying" => {
                library::handle(&mut ctx, endpoint).await?
            }
            "ping"
            | "getLicense"
            | "getOpenSubsonicExtensions"
            | "tokenInfo"
            | "getUser"
            | "getUsers"
            | "getMusicFolders"
            | "getScanStatus"
            | "startScan"
            | "getBookmarks"
            | "getInternetRadioStations"
            | "getPodcasts"
            | "getNewestPodcasts"
            | "getShares"
            | "getVideos"
            | "getAvatar" => system::handle(&mut ctx, endpoint).await?,
            _ => catalog::handle(&mut ctx, endpoint).await?,
        };
        ctx.ids.flush(&ctx.host).await?;
        Ok(format.response(&version, method, Ok(payload)))
    }
    .await;
    result.unwrap_or_else(|error| format.response(&version, method, Err(error)))
}

/// 与 Go 路由表逐项对照，另含 OpenSubsonic API 密钥的 tokenInfo。
pub const ENDPOINTS: &[&str] = &[
    "ping",
    "getLicense",
    "getOpenSubsonicExtensions",
    "tokenInfo",
    "getUser",
    "getUsers",
    "getScanStatus",
    "startScan",
    "getMusicFolders",
    "getIndexes",
    "getArtists",
    "getMusicDirectory",
    "getGenres",
    "getArtist",
    "getArtistInfo",
    "getArtistInfo2",
    "getAlbum",
    "getAlbumInfo",
    "getAlbumInfo2",
    "getSong",
    "getTopSongs",
    "getSimilarSongs",
    "getSimilarSongs2",
    "getAlbumList",
    "getAlbumList2",
    "getRandomSongs",
    "getSongsByGenre",
    "getNowPlaying",
    "getStarred",
    "getStarred2",
    "search",
    "search2",
    "search3",
    "getPlaylists",
    "getPlaylist",
    "createPlaylist",
    "updatePlaylist",
    "deletePlaylist",
    "stream",
    "download",
    "getCoverArt",
    "getLyrics",
    "getLyricsBySongId",
    "star",
    "unstar",
    "setRating",
    "scrobble",
    "getPlayQueue",
    "savePlayQueue",
    "getBookmarks",
    "getInternetRadioStations",
    "getPodcasts",
    "getNewestPodcasts",
    "getShares",
    "getVideos",
    "getAvatar",
    "getSongLists",
];
