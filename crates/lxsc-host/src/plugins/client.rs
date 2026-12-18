use std::{path::Path, time::Duration};

use lxsc_proto::{
    AlbumRef, ArtistRef, ConfigureRequest, Empty, ErrorCode, ErrorResponse, HandshakeResponse,
    Lyrics, Page, PicResponse, PlatformCapability, PluginError, Track, TrackMediaRequest, header,
    path,
    platform::*,
    source::{LoadInstanceRequest, LoadInstanceResponse, MusicUrlRequest, MusicUrlResponse},
    validate_handle,
};
use reqwest::{
    Client, Method, RequestBuilder, Response, StatusCode, header::HeaderValue, redirect::Policy,
};
use serde::de::DeserializeOwned;

const LOAD_TIMEOUT: Duration = Duration::from_secs(15);
const URL_TIMEOUT: Duration = Duration::from_secs(4);
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const LYRIC_TIMEOUT: Duration = Duration::from_secs(8);
const PLATFORM_TIMEOUT: Duration = Duration::from_secs(45);
const SOURCE_OTHER_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("插件调用超时")]
    Timeout,
    #[error("插件通信失败：{0}")]
    Transport(reqwest::Error),
    #[error("插件拒绝请求（HTTP {status}）：{error:?}")]
    Remote {
        status: StatusCode,
        error: PluginError,
    },
    #[error("插件响应不合法：{0}")]
    InvalidResponse(&'static str),
    #[error("实例句柄不合法")]
    InvalidHandle,
    #[error("插件未声明此平台能力")]
    Unsupported,
}

impl From<reqwest::Error> for CallError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport(error)
        }
    }
}

#[derive(Clone)]
pub(crate) struct Connection {
    client: Client,
    authorization: HeaderValue,
}

impl Connection {
    pub(crate) fn new(socket: &Path, token: &str) -> anyhow::Result<Self> {
        let client = Client::builder()
            .unix_socket(socket.to_owned())
            .no_proxy()
            .redirect(Policy::none())
            // 调用取消时不会把未消费的连接放回连接池。
            .pool_max_idle_per_host(0)
            .http1_only()
            .build()?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        Ok(Self {
            client,
            authorization,
        })
    }

    fn request(&self, method: Method, path: &str, deadline: Duration) -> RequestBuilder {
        self.client
            .request(method, format!("http://socket.invalid{path}"))
            .header(reqwest::header::AUTHORIZATION, self.authorization.clone())
            .header(header::DEADLINE_MS, deadline.as_millis().to_string())
            .timeout(deadline)
    }

    pub(crate) async fn handshake(
        &self,
        deadline: Duration,
    ) -> Result<HandshakeResponse, CallError> {
        json(self.request(Method::GET, path::HANDSHAKE, deadline)).await
    }

    pub(crate) async fn configure(&self, input: &ConfigureRequest) -> Result<(), CallError> {
        no_content(
            self.request(Method::POST, path::CONFIGURE, CONTROL_TIMEOUT)
                .json(input),
        )
        .await
    }

    pub(crate) async fn health(&self) -> Result<(), CallError> {
        no_content(self.request(Method::GET, path::HEALTH, CONTROL_TIMEOUT)).await
    }

    pub(crate) async fn shutdown(&self) -> Result<(), CallError> {
        no_content(self.request(Method::POST, path::SHUTDOWN, CONTROL_TIMEOUT)).await
    }
}

async fn checked(request: RequestBuilder) -> Result<Response, CallError> {
    let response = request.send().await?;
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        let ErrorResponse { error } = response.json().await.map_err(|error| {
            if error.is_timeout() {
                CallError::Timeout
            } else {
                CallError::InvalidResponse("错误正文不符合协议")
            }
        })?;
        Err(CallError::Remote { status, error })
    }
}

async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, CallError> {
    checked(request).await?.json().await.map_err(|error| {
        if error.is_timeout() {
            CallError::Timeout
        } else {
            CallError::InvalidResponse("JSON 正文不符合协议")
        }
    })
}

async fn no_content(request: RequestBuilder) -> Result<(), CallError> {
    if checked(request).await?.status() == StatusCode::NO_CONTENT {
        Ok(())
    } else {
        Err(CallError::InvalidResponse("应返回 HTTP 204"))
    }
}

fn check_url(response: &MusicUrlResponse) -> Result<(), CallError> {
    if response.validate().is_ok() && url::Url::parse(&response.url).is_ok_and(|url| url.has_host())
    {
        Ok(())
    } else {
        Err(CallError::Remote {
            status: StatusCode::BAD_GATEWAY,
            error: PluginError::new(ErrorCode::InvalidResponse, "取链地址不符合协议"),
        })
    }
}

/// 对一个就绪音源插件的某次启动的句柄；重启后应向监管器重新取客户端。
#[derive(Clone)]
pub struct SourceClient(Connection);

impl SourceClient {
    pub(crate) fn new(connection: Connection) -> Self {
        Self(connection)
    }

    fn request(
        &self,
        method: Method,
        template: &str,
        handle: &str,
        deadline: Duration,
    ) -> Result<RequestBuilder, CallError> {
        if !validate_handle(handle) {
            return Err(CallError::InvalidHandle);
        }
        Ok(self
            .0
            .request(method, &template.replace("{handle}", handle), deadline))
    }

    pub async fn load(
        &self,
        handle: &str,
        request: &LoadInstanceRequest,
    ) -> Result<LoadInstanceResponse, CallError> {
        json(
            self.request(Method::PUT, path::source::INSTANCE, handle, LOAD_TIMEOUT)?
                .json(request),
        )
        .await
    }

    pub async fn unload(&self, handle: &str) -> Result<(), CallError> {
        no_content(self.request(
            Method::DELETE,
            path::source::INSTANCE,
            handle,
            SOURCE_OTHER_TIMEOUT,
        )?)
        .await
    }

    pub async fn music_url(
        &self,
        handle: &str,
        request: &MusicUrlRequest,
    ) -> Result<MusicUrlResponse, CallError> {
        let response: MusicUrlResponse = json(
            self.request(Method::POST, path::source::MUSIC_URL, handle, URL_TIMEOUT)?
                .json(request),
        )
        .await?;
        check_url(&response)?;
        Ok(response)
    }

    pub async fn lyric(
        &self,
        handle: &str,
        request: &TrackMediaRequest,
    ) -> Result<Lyrics, CallError> {
        json(
            self.request(
                Method::POST,
                path::source::LYRIC,
                handle,
                SOURCE_OTHER_TIMEOUT,
            )?
            .json(request),
        )
        .await
    }

    pub async fn pic(
        &self,
        handle: &str,
        request: &TrackMediaRequest,
    ) -> Result<PicResponse, CallError> {
        json(
            self.request(
                Method::POST,
                path::source::PIC,
                handle,
                SOURCE_OTHER_TIMEOUT,
            )?
            .json(request),
        )
        .await
    }
}

/// 一个已启用的平台标识及其声明的能力。
#[derive(Clone)]
pub struct PlatformClient {
    connection: Connection,
    platform: String,
    capabilities: Vec<PlatformCapability>,
}

impl PlatformClient {
    pub(crate) fn new(
        connection: Connection,
        platform: String,
        capabilities: Vec<PlatformCapability>,
    ) -> Self {
        Self {
            connection,
            platform,
            capabilities,
        }
    }

    fn request(
        &self,
        template: &str,
        capability: PlatformCapability,
        deadline: Duration,
    ) -> Result<RequestBuilder, CallError> {
        if !self.capabilities.contains(&capability) {
            return Err(CallError::Unsupported);
        }
        Ok(self.connection.request(
            Method::POST,
            &template.replace("{platform}", &self.platform),
            deadline,
        ))
    }
}

macro_rules! platform_calls {
    ($(($method:ident, $path:ident, $capability:ident, $deadline:ident, $input:ty, $output:ty)),+ $(,)?) => {
        impl PlatformClient {
            $(pub async fn $method(&self, request: &$input) -> Result<$output, CallError> {
                json(self.request(path::platform::$path, PlatformCapability::$capability, $deadline)?.json(request)).await
            })+
        }
    };
}

platform_calls!(
    (
        search_tracks,
        SEARCH_TRACKS,
        SearchTracks,
        SEARCH_TIMEOUT,
        SearchRequest,
        Page<Track>
    ),
    (
        search_artists,
        SEARCH_ARTISTS,
        SearchArtists,
        SEARCH_TIMEOUT,
        SearchRequest,
        Page<ArtistRef>
    ),
    (
        search_albums,
        SEARCH_ALBUMS,
        SearchAlbums,
        SEARCH_TIMEOUT,
        SearchRequest,
        Page<AlbumRef>
    ),
    (track, TRACK, Track, PLATFORM_TIMEOUT, TrackRequest, Track),
    (
        boards,
        BOARDS,
        Boards,
        PLATFORM_TIMEOUT,
        Empty,
        BoardsResponse
    ),
    (
        board_tracks,
        BOARD_TRACKS,
        Boards,
        PLATFORM_TIMEOUT,
        IdPageRequest,
        BoardTracksResponse
    ),
    (
        songlist_tags,
        SONGLIST_TAGS,
        SonglistTags,
        PLATFORM_TIMEOUT,
        Empty,
        SonglistTagsResponse
    ),
    (
        songlists,
        SONGLISTS,
        Songlists,
        PLATFORM_TIMEOUT,
        SonglistsRequest,
        SonglistsResponse
    ),
    (
        songlist,
        SONGLIST,
        Songlists,
        PLATFORM_TIMEOUT,
        IdPageRequest,
        SonglistResponse
    ),
    (
        artist,
        ARTIST,
        Artist,
        PLATFORM_TIMEOUT,
        ArtistRequest,
        ArtistResponse
    ),
    (
        artist_albums,
        ARTIST_ALBUMS,
        ArtistAlbums,
        PLATFORM_TIMEOUT,
        ArtistAlbumsRequest,
        Page<AlbumRef>
    ),
    (
        album,
        ALBUM,
        Album,
        PLATFORM_TIMEOUT,
        AlbumRequest,
        AlbumResponse
    ),
    (
        lyric,
        LYRIC,
        Lyric,
        LYRIC_TIMEOUT,
        TrackMediaRequest,
        Lyrics
    ),
    (
        pic,
        PIC,
        Pic,
        PLATFORM_TIMEOUT,
        TrackMediaRequest,
        PicResponse
    ),
);
