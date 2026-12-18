//! 协议 8.4 的十八个资料库接口；身份由插件证明，权限/事务统一交给 Library。

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    routing::post,
};
use lxsc_proto::{host::*, path::host as paths};

use super::{ApiError, CallingPlugin, json};
use crate::{AppState, library::LibraryError};

type Input<T> = Result<Json<T>, JsonRejection>;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(paths::LIBRARY_TRACKS, post(library_tracks))
        .route(paths::LIBRARY_CONTAINS, post(library_contains))
        .route(paths::LIBRARY_SEARCH, post(library_search))
        .route(paths::PLAYLISTS_LIST, post(playlists_list))
        .route(paths::PLAYLISTS_GET, post(playlists_get))
        .route(paths::PLAYLISTS_CREATE, post(playlists_create))
        .route(paths::PLAYLISTS_UPDATE, post(playlists_update))
        .route(
            paths::PLAYLISTS_TRACKS_REPLACE,
            post(playlists_tracks_replace),
        )
        .route(paths::PLAYLISTS_TRACKS_ADD, post(playlists_tracks_add))
        .route(
            paths::PLAYLISTS_TRACKS_REMOVE,
            post(playlists_tracks_remove),
        )
        .route(paths::PLAYLISTS_DELETE, post(playlists_delete))
        .route(paths::PLAYLISTS_COVER_PUT, post(playlists_cover_put))
        .route(paths::STARS_SET, post(stars_set))
        .route(paths::STARS_LIST, post(stars_list))
        .route(paths::RATINGS_SET, post(ratings_set))
        .route(paths::RATINGS_LIST, post(ratings_list))
        .route(paths::QUEUE_GET, post(queue_get))
        .route(paths::QUEUE_PUT, post(queue_put))
}

impl From<LibraryError> for ApiError {
    fn from(error: LibraryError) -> Self {
        Self {
            status: http::StatusCode::from_u16(error.0.code.http_status()).expect("有效协议状态码"),
            error: error.0,
        }
    }
}

async fn library_tracks(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<UserIdRequest>,
) -> Result<Json<IdsResponse>, ApiError> {
    Ok(Json(IdsResponse {
        ids: state.library.tracks(json(input)?.user_id).await?,
    }))
}
async fn library_contains(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<LibraryContainsRequest>,
) -> Result<Json<IdsResponse>, ApiError> {
    let input = json(input)?;
    Ok(Json(IdsResponse {
        ids: state
            .library
            .contains(input.user_id, input.track_ids)
            .await?,
    }))
}
async fn library_search(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<LibrarySearchRequest>,
) -> Result<Json<TrackItemsResponse>, ApiError> {
    Ok(Json(TrackItemsResponse {
        items: state.library.search(json(input)?).await?,
    }))
}
async fn playlists_list(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<UserIdRequest>,
) -> Result<Json<PlaylistsListResponse>, ApiError> {
    Ok(Json(PlaylistsListResponse {
        items: state.library.list(json(input)?.user_id).await?,
    }))
}
async fn playlists_get(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<UserPlaylistRequest>,
) -> Result<Json<PlaylistResponse>, ApiError> {
    let input = json(input)?;
    Ok(Json(PlaylistResponse {
        playlist: state.library.get(input.user_id, &input.id).await?,
    }))
}
async fn playlists_create(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<PlaylistsCreateRequest>,
) -> Result<Json<PlaylistResponse>, ApiError> {
    Ok(Json(PlaylistResponse {
        playlist: state.library.create(json(input)?).await?,
    }))
}
async fn playlists_update(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<PlaylistsUpdateRequest>,
) -> Result<Json<PlaylistResponse>, ApiError> {
    Ok(Json(PlaylistResponse {
        playlist: state.library.update(json(input)?).await?,
    }))
}
async fn playlists_tracks_replace(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<PlaylistsTracksReplaceRequest>,
) -> Result<Json<PlaylistResponse>, ApiError> {
    Ok(Json(PlaylistResponse {
        playlist: state.library.replace(json(input)?).await?,
    }))
}
async fn playlists_tracks_add(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<PlaylistsTracksAddRequest>,
) -> Result<Json<PlaylistsTracksAddResponse>, ApiError> {
    Ok(Json(PlaylistsTracksAddResponse {
        added: state.library.add(json(input)?).await?,
    }))
}
async fn playlists_tracks_remove(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<PlaylistsTracksRemoveRequest>,
) -> Result<Json<PlaylistsTracksRemoveResponse>, ApiError> {
    Ok(Json(PlaylistsTracksRemoveResponse {
        removed: state.library.remove(json(input)?).await?,
    }))
}
async fn playlists_delete(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<UserPlaylistRequest>,
) -> Result<Json<Empty>, ApiError> {
    let input = json(input)?;
    state.library.delete(input.user_id, &input.id).await?;
    Ok(Json(Empty {}))
}
async fn playlists_cover_put(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<PlaylistsCoverPutRequest>,
) -> Result<Json<PlaylistsCoverPutResponse>, ApiError> {
    Ok(Json(PlaylistsCoverPutResponse {
        cover_id: state.library.put_cover(json(input)?).await?,
    }))
}
async fn stars_set(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<StarsSetRequest>,
) -> Result<Json<Empty>, ApiError> {
    state.library.set_stars(json(input)?).await?;
    Ok(Json(Empty {}))
}
async fn stars_list(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<StarsListRequest>,
) -> Result<Json<StarsListResponse>, ApiError> {
    let input = json(input)?;
    Ok(Json(StarsListResponse {
        items: state.library.stars(input.user_id, input.kind).await?,
    }))
}
async fn ratings_set(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<RatingsSetRequest>,
) -> Result<Json<Empty>, ApiError> {
    state.library.set_rating(json(input)?).await?;
    Ok(Json(Empty {}))
}
async fn ratings_list(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<UserIdRequest>,
) -> Result<Json<RatingsListResponse>, ApiError> {
    Ok(Json(RatingsListResponse {
        items: state.library.ratings(json(input)?.user_id).await?,
    }))
}
async fn queue_get(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<UserIdRequest>,
) -> Result<Json<QueueGetResponse>, ApiError> {
    Ok(Json(QueueGetResponse {
        queue: state.library.queue(json(input)?.user_id).await?,
    }))
}
async fn queue_put(
    State(state): State<AppState>,
    _caller: CallingPlugin,
    input: Input<QueuePutRequest>,
) -> Result<Json<Empty>, ApiError> {
    state.library.put_queue(json(input)?).await?;
    Ok(Json(Empty {}))
}
