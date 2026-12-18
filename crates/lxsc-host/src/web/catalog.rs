//! 网页播放器和在线歌单导入的只读曲库接口。认证统一经 LoggedInUser，业务可直接调用 Catalog 测试。

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    response::Response,
    routing::{get, post},
};
use lxsc_proto::{ErrorCode, Lyrics, host::*};

use crate::{
    AppState,
    catalog::{CatalogError, SearchKind, http::search_response, public_tracks},
};

use super::{LoggedInUser, WebError};

type Input<T> = Result<Json<T>, JsonRejection>;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/catalog/platforms", get(platforms))
        .route("/catalog/track", post(track))
        .route("/catalog/tracks", post(tracks))
        .route("/catalog/search/tracks", post(search_tracks))
        .route("/catalog/search/artists", post(search_artists))
        .route("/catalog/search/albums", post(search_albums))
        .route("/catalog/artist", post(artist))
        .route("/catalog/artist/albums", post(artist_albums))
        .route("/catalog/artist/tracks", post(artist_tracks))
        .route("/catalog/album", post(album))
        .route("/catalog/boards", post(boards))
        .route("/catalog/board", post(board))
        .route("/catalog/songlists", post(songlists))
        .route("/catalog/songlist-tags", post(songlist_tags))
        .route("/catalog/songlist", post(songlist))
        .route("/catalog/lyric", post(lyric))
        .route("/catalog/lyric/find", post(lyric_find))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
}

impl From<CatalogError> for WebError {
    fn from(error: CatalogError) -> Self {
        Self::from_protocol(error.protocol())
    }
}

fn input<T>(input: Input<T>) -> Result<T, WebError> {
    match input {
        Ok(Json(input)) => Ok(input),
        Err(error) if error.status() == http::StatusCode::PAYLOAD_TOO_LARGE => Err(WebError::new(
            ErrorCode::LimitExceeded,
            "曲库请求体超过 8 MiB",
        )),
        Err(_) => Err(WebError::new(
            ErrorCode::BadRequest,
            "请求体必须符合曲库接口的 JSON 格式",
        )),
    }
}

async fn platforms(
    State(state): State<AppState>,
    _user: LoggedInUser,
) -> Result<Json<serde_json::Value>, WebError> {
    let platforms = state.catalog.search_platforms().await?;
    Ok(Json(
        serde_json::json!({ "items": platforms.into_iter().map(|platform| serde_json::json!({"id": platform.id, "name": platform.name})).collect::<Vec<_>>() }),
    ))
}

async fn track(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogTrackRequest>,
) -> Result<Json<CatalogTrackResponse>, WebError> {
    let body = input(body)?;
    Ok(Json(CatalogTrackResponse {
        track: state
            .catalog
            .track(&body.id, body.local_only.unwrap_or(false))
            .await?
            .without_extra(),
    }))
}

async fn tracks(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogTracksRequest>,
) -> Result<Json<TrackItemsResponse>, WebError> {
    Ok(Json(TrackItemsResponse {
        items: public_tracks(state.catalog.tracks(&input(body)?.ids).await?),
    }))
}

async fn search_tracks(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogSearchTracksRequest>,
) -> Result<Response, WebError> {
    Ok(search_response(&state.catalog, input(body)?, SearchKind::Tracks).await?)
}

async fn search_artists(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogSearchTracksRequest>,
) -> Result<Response, WebError> {
    Ok(search_response(&state.catalog, input(body)?, SearchKind::Artists).await?)
}

async fn search_albums(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogSearchTracksRequest>,
) -> Result<Response, WebError> {
    Ok(search_response(&state.catalog, input(body)?, SearchKind::Albums).await?)
}

async fn artist(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<ArtistRequest>,
) -> Result<Json<ArtistResponse>, WebError> {
    Ok(Json(state.catalog.artist(input(body)?.artist).await?))
}

async fn artist_albums(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogArtistAlbumsRequest>,
) -> Result<Json<AlbumPageResponse>, WebError> {
    let body = input(body)?;
    Ok(Json(
        state.catalog.artist_albums(body.artist, body.page).await?,
    ))
}

async fn artist_tracks(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogArtistTracksRequest>,
) -> Result<Json<TrackItemsResponse>, WebError> {
    let body = input(body)?;
    Ok(Json(TrackItemsResponse {
        items: public_tracks(state.catalog.artist_tracks(body.artist, body.limit).await?),
    }))
}

async fn album(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<AlbumRequest>,
) -> Result<Json<AlbumResponse>, WebError> {
    let mut result = state.catalog.album(input(body)?.album).await?;
    result.items = public_tracks(result.items);
    Ok(Json(result))
}

async fn boards(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogBoardsRequest>,
) -> Result<Json<CatalogBoardsResponse>, WebError> {
    let body = input(body)?;
    Ok(Json(state.catalog.boards(body.platform.as_deref()).await?))
}

async fn board(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogBoardRequest>,
) -> Result<Json<CatalogBoardResponse>, WebError> {
    let mut result = state.catalog.board(&input(body)?.id).await?;
    result.items = public_tracks(result.items);
    Ok(Json(result))
}

async fn songlists(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogSonglistsRequest>,
) -> Result<Json<SonglistsResponse>, WebError> {
    Ok(Json(state.catalog.songlists(input(body)?).await?))
}

async fn songlist_tags(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogSonglistTagsRequest>,
) -> Result<Json<SonglistTagsResponse>, WebError> {
    Ok(Json(state.catalog.songlist_tags(input(body)?).await?))
}

async fn songlist(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogSonglistRequest>,
) -> Result<Json<SonglistResponse>, WebError> {
    let mut result = state.catalog.songlist(input(body)?).await?;
    result.page.items = public_tracks(result.page.items);
    Ok(Json(result))
}

async fn lyric(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogLyricRequest>,
) -> Result<Json<Lyrics>, WebError> {
    let body = input(body)?;
    Ok(Json(
        state
            .catalog
            .lyric(&body.track_id, body.cached_only.unwrap_or(false))
            .await?,
    ))
}

async fn lyric_find(
    State(state): State<AppState>,
    _user: LoggedInUser,
    body: Input<CatalogLyricFindRequest>,
) -> Result<Json<CatalogLyricFindResponse>, WebError> {
    let body = input(body)?;
    let mut result = state.catalog.lyric_find(&body.artist, &body.title).await?;
    result.track = result.track.without_extra();
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    #[tokio::test]
    async fn 所有网页曲库路由使用同一登录提取器() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_test(dir.path()).await;
        let app = router().with_state(state);
        for (method, path) in [
            ("GET", "/catalog/platforms"),
            ("POST", "/catalog/track"),
            ("POST", "/catalog/search/tracks"),
            ("POST", "/catalog/search/artists"),
            ("POST", "/catalog/search/albums"),
            ("POST", "/catalog/tracks"),
            ("POST", "/catalog/artist"),
            ("POST", "/catalog/artist/albums"),
            ("POST", "/catalog/artist/tracks"),
            ("POST", "/catalog/album"),
            ("POST", "/catalog/boards"),
            ("POST", "/catalog/board"),
            ("POST", "/catalog/songlists"),
            ("POST", "/catalog/songlist-tags"),
            ("POST", "/catalog/songlist"),
            ("POST", "/catalog/lyric"),
            ("POST", "/catalog/lyric/find"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .method(method)
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), http::StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    #[test]
    fn 正文校验无需登录提取器也能单测() {
        let result =
            input::<CatalogTracksRequest>(Ok(Json(CatalogTracksRequest { ids: Vec::new() })))
                .unwrap();
        assert!(result.ids.is_empty());
    }
}
