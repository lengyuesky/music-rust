//! 协议 8.3：只做鉴权提取、JSON 校验与输出投影，曲库业务由共享 Catalog 服务执行。

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    response::Response,
    routing::post,
};
use lxsc_proto::{Lyrics, host::*, path::host as paths};

use crate::{
    AppState,
    catalog::{CatalogError, SearchKind, http::search_response, public_tracks},
};

use super::{ApiError, CallingPlugin, json};

type Input<T> = Result<Json<T>, JsonRejection>;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(paths::CATALOG_TRACK, post(catalog_track))
        .route(paths::CATALOG_TRACKS, post(catalog_tracks))
        .route(paths::CATALOG_SEARCH_TRACKS, post(catalog_search_tracks))
        .route(paths::CATALOG_SEARCH_ARTISTS, post(catalog_search_artists))
        .route(paths::CATALOG_SEARCH_ALBUMS, post(catalog_search_albums))
        .route(paths::CATALOG_ARTIST, post(catalog_artist))
        .route(paths::CATALOG_ARTIST_ALBUMS, post(catalog_artist_albums))
        .route(paths::CATALOG_ARTIST_TRACKS, post(catalog_artist_tracks))
        .route(paths::CATALOG_ALBUM, post(catalog_album))
        .route(paths::CATALOG_BOARDS, post(catalog_boards))
        .route(paths::CATALOG_BOARD, post(catalog_board))
        .route(paths::CATALOG_SONGLISTS, post(catalog_songlists))
        .route(paths::CATALOG_SONGLIST_TAGS, post(catalog_songlist_tags))
        .route(paths::CATALOG_SONGLIST, post(catalog_songlist))
        .route(paths::CATALOG_LYRIC, post(catalog_lyric))
        .route(paths::CATALOG_LYRIC_FIND, post(catalog_lyric_find))
}

impl From<CatalogError> for ApiError {
    fn from(error: CatalogError) -> Self {
        let error = error.protocol();
        Self {
            status: http::StatusCode::from_u16(error.code.http_status()).expect("协议状态码有效"),
            error,
        }
    }
}

async fn catalog_track(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogTrackRequest>,
) -> Result<Json<CatalogTrackResponse>, ApiError> {
    let input = json(input)?;
    Ok(Json(CatalogTrackResponse {
        track: state
            .catalog
            .track(&input.id, input.local_only.unwrap_or(false))
            .await?
            .without_extra(),
    }))
}

async fn catalog_tracks(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogTracksRequest>,
) -> Result<Json<TrackItemsResponse>, ApiError> {
    Ok(Json(TrackItemsResponse {
        items: public_tracks(state.catalog.tracks(&json(input)?.ids).await?),
    }))
}

async fn catalog_search_tracks(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogSearchTracksRequest>,
) -> Result<Response, ApiError> {
    Ok(search_response(&state.catalog, json(input)?, SearchKind::Tracks).await?)
}

// 元数据搜索接受可选 stream 扩展，不改 lxsc-proto 的既有 Page<T> 或客户端公开接口。
async fn catalog_search_artists(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogSearchTracksRequest>,
) -> Result<Response, ApiError> {
    Ok(search_response(&state.catalog, json(input)?, SearchKind::Artists).await?)
}

async fn catalog_search_albums(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogSearchTracksRequest>,
) -> Result<Response, ApiError> {
    Ok(search_response(&state.catalog, json(input)?, SearchKind::Albums).await?)
}

async fn catalog_artist(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<ArtistRequest>,
) -> Result<Json<ArtistResponse>, ApiError> {
    Ok(Json(state.catalog.artist(json(input)?.artist).await?))
}

async fn catalog_artist_albums(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogArtistAlbumsRequest>,
) -> Result<Json<AlbumPageResponse>, ApiError> {
    let input = json(input)?;
    Ok(Json(
        state
            .catalog
            .artist_albums(input.artist, input.page)
            .await?,
    ))
}

async fn catalog_artist_tracks(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogArtistTracksRequest>,
) -> Result<Json<TrackItemsResponse>, ApiError> {
    let input = json(input)?;
    Ok(Json(TrackItemsResponse {
        items: public_tracks(
            state
                .catalog
                .artist_tracks(input.artist, input.limit)
                .await?,
        ),
    }))
}

async fn catalog_album(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<AlbumRequest>,
) -> Result<Json<AlbumResponse>, ApiError> {
    let mut result = state.catalog.album(json(input)?.album).await?;
    result.items = public_tracks(result.items);
    Ok(Json(result))
}

async fn catalog_boards(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogBoardsRequest>,
) -> Result<Json<CatalogBoardsResponse>, ApiError> {
    let input = json(input)?;
    Ok(Json(state.catalog.boards(input.platform.as_deref()).await?))
}

async fn catalog_board(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogBoardRequest>,
) -> Result<Json<CatalogBoardResponse>, ApiError> {
    let mut result = state.catalog.board(&json(input)?.id).await?;
    result.items = public_tracks(result.items);
    Ok(Json(result))
}

async fn catalog_songlists(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogSonglistsRequest>,
) -> Result<Json<SonglistsResponse>, ApiError> {
    Ok(Json(state.catalog.songlists(json(input)?).await?))
}

async fn catalog_songlist_tags(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogSonglistTagsRequest>,
) -> Result<Json<SonglistTagsResponse>, ApiError> {
    Ok(Json(state.catalog.songlist_tags(json(input)?).await?))
}

async fn catalog_songlist(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogSonglistRequest>,
) -> Result<Json<SonglistResponse>, ApiError> {
    let mut result = state.catalog.songlist(json(input)?).await?;
    result.page.items = public_tracks(result.page.items);
    Ok(Json(result))
}

async fn catalog_lyric(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogLyricRequest>,
) -> Result<Json<Lyrics>, ApiError> {
    let input = json(input)?;
    Ok(Json(
        state
            .catalog
            .lyric(&input.track_id, input.cached_only.unwrap_or(false))
            .await?,
    ))
}

async fn catalog_lyric_find(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<CatalogLyricFindRequest>,
) -> Result<Json<CatalogLyricFindResponse>, ApiError> {
    let input = json(input)?;
    let mut result = state
        .catalog
        .lyric_find(&input.artist, &input.title)
        .await?;
    result.track = result.track.without_extra();
    Ok(Json(result))
}
