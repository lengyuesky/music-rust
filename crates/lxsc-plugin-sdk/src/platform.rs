use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use axum::{Json, Router, extract::State, routing::post};
use lxsc_proto::{
    AlbumRef, ArtistRef, Empty, ErrorCode, Lyrics, Page, PicResponse, PluginError, PluginKind,
    Track, TrackMediaRequest, path, platform::*, validate_platform_id,
};

use crate::{
    PluginContext, PluginResult,
    runtime::{self, ApiJson, ApiPath, PluginRoutes, WireError, WireResult},
};

pub async fn run_platform(version: &str, plugin: impl PlatformPlugin) -> Result<()> {
    runtime::run(version, PluginKind::Platform, |context| {
        PluginRoutes::Typed(platform_router(plugin, context))
    })
    .await
}

struct PlatformState<P> {
    plugin: P,
    context: PluginContext,
}

macro_rules! platform_routes {
    ($(($required:ident, $required_path:ident, $required_in:ty, $required_out:ty)),+;
     $(($optional:ident, $optional_path:ident, $optional_in:ty, $optional_out:ty)),+ $(,)?) => {
        /// 搜索曲目和读取曲目是必备能力，其它方法默认返回 `unsupported`。
        /// 调用 future 可被取消，不要让独立派生的任务脱离此次调用。
        #[async_trait]
        pub trait PlatformPlugin: Send + Sync + 'static {
            $(async fn $required(&self, ctx: &PluginContext, platform: &str, request: $required_in) -> PluginResult<$required_out>;)+
            $(async fn $optional(&self, _ctx: &PluginContext, _platform: &str, _request: $optional_in) -> PluginResult<$optional_out> {
                Err(PluginError::new(ErrorCode::Unsupported, "不提供此平台能力"))
            })+
        }

        fn platform_router<P: PlatformPlugin>(plugin: P, context: PluginContext) -> Router {
            Router::new()
                $(.route(path::platform::$required_path, post($required::<P>)))+
                $(.route(path::platform::$optional_path, post($optional::<P>)))+
                .with_state(Arc::new(PlatformState { plugin, context }))
        }

        $(handler!($required, $required_in, $required_out);)+
        $(handler!($optional, $optional_in, $optional_out);)+
    };
}

macro_rules! handler {
    ($name:ident, $input:ty, $output:ty) => {
        async fn $name<P: PlatformPlugin>(
            State(state): State<Arc<PlatformState<P>>>,
            ApiPath(platform): ApiPath,
            ApiJson(request): ApiJson<$input>,
        ) -> WireResult<Json<$output>> {
            if !validate_platform_id(&platform) {
                return Err(WireError::new(ErrorCode::BadRequest, "平台标识不合法"));
            }
            Ok(Json(
                state
                    .plugin
                    .$name(&state.context, &platform, request)
                    .await?,
            ))
        }
    };
}

platform_routes!(
    (search_tracks, SEARCH_TRACKS, SearchRequest, Page<Track>),
    (track, TRACK, TrackRequest, Track);
    (search_artists, SEARCH_ARTISTS, SearchRequest, Page<ArtistRef>),
    (search_albums, SEARCH_ALBUMS, SearchRequest, Page<AlbumRef>),
    (boards, BOARDS, Empty, BoardsResponse),
    (board_tracks, BOARD_TRACKS, IdPageRequest, BoardTracksResponse),
    (songlists, SONGLISTS, SonglistsRequest, SonglistsResponse),
    (songlist_tags, SONGLIST_TAGS, Empty, SonglistTagsResponse),
    (songlist, SONGLIST, IdPageRequest, SonglistResponse),
    (artist, ARTIST, ArtistRequest, ArtistResponse),
    (artist_albums, ARTIST_ALBUMS, ArtistAlbumsRequest, Page<AlbumRef>),
    (album, ALBUM, AlbumRequest, AlbumResponse),
    (lyric, LYRIC, TrackMediaRequest, Lyrics),
    (pic, PIC, TrackMediaRequest, PicResponse),
);
