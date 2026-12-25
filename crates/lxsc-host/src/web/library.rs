//! Cookie 用户的资料库 API；请求不接受 userId，所有写入复用宿主资料库服务。

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::PathRejection},
    routing::{get, patch, post},
};
use lxsc_proto::{Page, Track, host::*};
use serde::Deserialize;

use super::{
    LoggedInUser, WebError,
    extract::{PageQuery, PageResponse, WebJson, WebQuery},
};
use crate::{
    AppState,
    catalog::public_tracks,
    db::PlaylistListScope,
    library::{
        ImportRequest, ImportResult, LibraryError, PlaylistHistory, Subscription,
        SubscriptionInput, SyncResult, TrackReplacement,
    },
};

impl From<LibraryError> for WebError {
    fn from(error: LibraryError) -> Self {
        Self::from_protocol(error.0)
    }
}

pub(crate) fn page<T>(items: Vec<T>, query: &PageQuery) -> PageResponse<T> {
    let total = items.len() as u64;
    query.response(
        items
            .into_iter()
            .skip(query.offset() as usize)
            .take(query.limit as usize)
            .collect(),
        total,
    )
}
fn id(path: Result<Path<String>, PathRejection>) -> Result<String, WebError> {
    path.map(|Path(id)| id)
        .map_err(|_| WebError::new(lxsc_proto::ErrorCode::BadRequest, "歌单 ID 格式无效"))
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/library/tracks", get(tracks))
        .route("/library/contains", post(contains))
        .route("/library/search", get(search))
        .route("/library/playlists", get(playlists).post(create))
        .route(
            "/library/playlists/cover",
            post(cover).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/library/playlists/{id}",
            get(playlist).patch(update).delete(delete),
        )
        .route(
            "/library/playlists/{id}/tracks",
            get(playlist_tracks).put(replace).patch(replace_track),
        )
        .route("/library/playlists/{id}/tracks/add", post(add))
        .route("/library/playlists/{id}/tracks/remove", post(remove))
        .route("/library/playlists/{id}/history", get(history))
        .route(
            "/library/playlists/{id}/history/{historyId}/restore",
            post(restore),
        )
        .route(
            "/library/playlists/{id}/subscription",
            get(subscription)
                .put(put_subscription)
                .delete(cancel_subscription),
        )
        .route("/library/playlists/{id}/subscription/sync", post(sync))
        .route(
            "/library/import",
            post(import).layer(DefaultBodyLimit::max(44 * 1024 * 1024)),
        )
        .route("/library/stars", get(stars).post(set_stars))
        .route("/library/stars/contains", post(stars_contains))
        .route("/library/ratings", get(ratings).put(set_rating))
        .route("/library/queue", get(queue).put(put_queue))
        .route("/library/queue/position", patch(patch_queue_position))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateBody {
    name: String,
    comment: Option<String>,
    public: Option<bool>,
    track_ids: Option<Vec<String>>,
    cover_id: Option<String>,
    owner_id: Option<i64>,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PlaylistsQuery {
    scope: Option<String>,
    owner_id: Option<i64>,
    query: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateBody {
    name: Option<String>,
    comment: Option<String>,
    public: Option<bool>,
    cover_id: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct SearchQuery {
    query: String,
    #[serde(rename = "includeTotal")]
    include_total: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IdsBody {
    track_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplaceBody {
    track_ids: Vec<String>,
    expected_revision: Option<u64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddBody {
    track_ids: Vec<String>,
    at: PlaylistInsertAt,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CoverBody {
    content_type: String,
    #[serde(rename = "dataB64")]
    data_b64: String,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RestoreBody {
    expected_revision: Option<u64>,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SyncBody {
    expected_revision: Option<u64>,
    expected_version: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StarsBody {
    starred: bool,
    items: Vec<StarItem>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct StarsQuery {
    kind: Option<StarKind>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RatingBody {
    track_id: String,
    rating: u8,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueBody {
    queue: Queue,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StarsContainsBody {
    items: Vec<StarItem>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QueuePositionBody {
    current_id: Option<String>,
    position_ms: u64,
    changed_by: String,
}
#[derive(serde::Serialize)]
struct StarsContainsResponse {
    starred: Vec<bool>,
}
#[derive(serde::Serialize)]
struct QueuePositionResponse {
    updated: bool,
}
#[derive(serde::Serialize)]
struct SubscriptionResponse {
    subscription: Option<Subscription>,
}

async fn tracks(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
) -> Result<Json<PageResponse<Track>>, WebError> {
    let ids = state.library.tracks(user.id).await?;
    let total = ids.len() as u64;
    let ids: Vec<_> = ids
        .into_iter()
        .skip(query.offset() as usize)
        .take(query.limit as usize)
        .collect();
    Ok(Json(
        query.response(
            public_tracks(
                state
                    .catalog
                    .tracks(&ids)
                    .await
                    .map_err(|error| WebError::from_protocol(error.protocol()))?,
            ),
            total,
        ),
    ))
}
async fn contains(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<IdsBody>,
) -> Result<Json<IdsResponse>, WebError> {
    Ok(Json(IdsResponse {
        ids: state.library.contains(user.id, input.track_ids).await?,
    }))
}
async fn search(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
    WebQuery(search): WebQuery<SearchQuery>,
) -> Result<Json<Page<Track>>, WebError> {
    Ok(Json(
        state
            .library
            .search_for_with_total(
                user.id,
                &search.query,
                query.limit,
                query.offset() as u64,
                search.include_total.unwrap_or(true),
            )
            .await?,
    ))
}
async fn playlists(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
    WebQuery(filter): WebQuery<PlaylistsQuery>,
) -> Result<Json<PageResponse<Playlist>>, WebError> {
    let scope = match filter.scope.as_deref().map(str::trim) {
        None | Some("") | Some("default") => PlaylistListScope::Default,
        Some("mine") => PlaylistListScope::Mine,
        Some("all") => PlaylistListScope::All,
        Some(_) => {
            return Err(WebError::new(
                lxsc_proto::ErrorCode::BadRequest,
                "scope 必须为 default、mine 或 all",
            ));
        }
    };
    if filter.owner_id.is_some_and(|id| id <= 0) {
        return Err(WebError::new(
            lxsc_proto::ErrorCode::BadRequest,
            "ownerId 必须是正整数",
        ));
    }
    Ok(Json(page(
        state
            .library
            .list_filtered(user.id, scope, filter.owner_id, filter.query)
            .await?,
        &query,
    )))
}
async fn playlist(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<PlaylistResponse>, WebError> {
    Ok(Json(PlaylistResponse {
        playlist: state.library.get(user.id, &id(path)?).await?,
    }))
}
async fn playlist_tracks(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    query: PageQuery,
) -> Result<Json<PageResponse<Track>>, WebError> {
    let playlist = state.library.get(user.id, &id(path)?).await?;
    let ids: Vec<_> = playlist
        .track_ids
        .unwrap_or_default()
        .into_iter()
        .skip(query.offset() as usize)
        .take(query.limit as usize)
        .collect();
    Ok(Json(
        query.response(
            public_tracks(
                state
                    .catalog
                    .tracks(&ids)
                    .await
                    .map_err(|error| WebError::from_protocol(error.protocol()))?,
            ),
            playlist.track_count,
        ),
    ))
}
async fn create(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<CreateBody>,
) -> Result<Json<PlaylistResponse>, WebError> {
    let owner_id = input.owner_id.unwrap_or(user.id);
    if owner_id <= 0 {
        return Err(WebError::new(
            lxsc_proto::ErrorCode::BadRequest,
            "ownerId 必须是正整数",
        ));
    }
    if owner_id != user.id && !user.is_admin {
        return Err(WebError::new(
            lxsc_proto::ErrorCode::Forbidden,
            "仅管理员可为其他用户创建歌单",
        ));
    }
    Ok(Json(PlaylistResponse {
        playlist: state
            .library
            .create_for(
                user.id,
                PlaylistsCreateRequest {
                    user_id: owner_id,
                    name: input.name,
                    comment: input.comment,
                    public: input.public,
                    track_ids: input.track_ids,
                    cover_id: input.cover_id,
                },
            )
            .await?,
    }))
}
async fn update(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    WebJson(input): WebJson<UpdateBody>,
) -> Result<Json<PlaylistResponse>, WebError> {
    Ok(Json(PlaylistResponse {
        playlist: state
            .library
            .update(PlaylistsUpdateRequest {
                user_id: user.id,
                id: id(path)?,
                name: input.name,
                comment: input.comment,
                public: input.public,
                cover_id: input.cover_id,
            })
            .await?,
    }))
}
async fn replace(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    WebJson(input): WebJson<ReplaceBody>,
) -> Result<Json<PlaylistResponse>, WebError> {
    Ok(Json(PlaylistResponse {
        playlist: state
            .library
            .replace(PlaylistsTracksReplaceRequest {
                user_id: user.id,
                id: id(path)?,
                track_ids: input.track_ids,
                expected_revision: input.expected_revision,
            })
            .await?,
    }))
}
async fn replace_track(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    WebJson(change): WebJson<TrackReplacement>,
) -> Result<Json<PlaylistResponse>, WebError> {
    Ok(Json(PlaylistResponse {
        playlist: state
            .library
            .replace_track(user.id, id(path)?, change)
            .await?,
    }))
}
async fn add(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    WebJson(input): WebJson<AddBody>,
) -> Result<Json<PlaylistsTracksAddResponse>, WebError> {
    Ok(Json(PlaylistsTracksAddResponse {
        added: state
            .library
            .add(PlaylistsTracksAddRequest {
                user_id: user.id,
                id: id(path)?,
                track_ids: input.track_ids,
                at: input.at,
            })
            .await?,
    }))
}
async fn remove(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    WebJson(input): WebJson<IdsBody>,
) -> Result<Json<PlaylistsTracksRemoveResponse>, WebError> {
    Ok(Json(PlaylistsTracksRemoveResponse {
        removed: state
            .library
            .remove(PlaylistsTracksRemoveRequest {
                user_id: user.id,
                id: id(path)?,
                track_ids: input.track_ids,
            })
            .await?,
    }))
}
async fn delete(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<Empty>, WebError> {
    state.library.delete(user.id, &id(path)?).await?;
    Ok(Json(Empty {}))
}
async fn cover(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<CoverBody>,
) -> Result<Json<PlaylistsCoverPutResponse>, WebError> {
    Ok(Json(PlaylistsCoverPutResponse {
        cover_id: state
            .library
            .put_cover(PlaylistsCoverPutRequest {
                user_id: user.id,
                content_type: input.content_type,
                data_b64: input.data_b64,
            })
            .await?,
    }))
}
async fn history(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    query: PageQuery,
) -> Result<Json<PageResponse<PlaylistHistory>>, WebError> {
    Ok(Json(page(
        state.library.history(user.id, &id(path)?).await?,
        &query,
    )))
}
async fn restore(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<(String, i64)>, PathRejection>,
    WebJson(input): WebJson<RestoreBody>,
) -> Result<Json<PlaylistResponse>, WebError> {
    let Path((id, history_id)) = path
        .map_err(|_| WebError::new(lxsc_proto::ErrorCode::BadRequest, "歌单或历史记录 ID 无效"))?;
    Ok(Json(PlaylistResponse {
        playlist: state
            .library
            .restore(user.id, &id, history_id, input.expected_revision)
            .await?,
    }))
}
async fn subscription(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<SubscriptionResponse>, WebError> {
    Ok(Json(SubscriptionResponse {
        subscription: state.library.subscription(user.id, &id(path)?).await?,
    }))
}
async fn put_subscription(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    WebJson(input): WebJson<SubscriptionInput>,
) -> Result<Json<SubscriptionResponse>, WebError> {
    Ok(Json(SubscriptionResponse {
        subscription: state
            .library
            .put_subscription(user.id, &id(path)?, input)
            .await?,
    }))
}
async fn cancel_subscription(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<Empty>, WebError> {
    state
        .library
        .put_subscription(
            user.id,
            &id(path)?,
            SubscriptionInput {
                platform: String::new(),
                input: String::new(),
                auto: false,
            },
        )
        .await?;
    Ok(Json(Empty {}))
}
async fn sync(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    path: Result<Path<String>, PathRejection>,
    WebJson(input): WebJson<SyncBody>,
) -> Result<Json<SyncResult>, WebError> {
    Ok(Json(
        state
            .library
            .sync_subscription(
                user.id,
                &id(path)?,
                input.expected_revision,
                input.expected_version.as_deref(),
            )
            .await?,
    ))
}
async fn import(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<ImportRequest>,
) -> Result<Json<ImportResult>, WebError> {
    Ok(Json(state.library.import(user.id, input).await?))
}
async fn stars(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
    WebQuery(filter): WebQuery<StarsQuery>,
) -> Result<Json<PageResponse<StarListItem>>, WebError> {
    Ok(Json(page(
        state.library.stars(user.id, filter.kind).await?,
        &query,
    )))
}
async fn set_stars(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<StarsBody>,
) -> Result<Json<Empty>, WebError> {
    state
        .library
        .set_stars(StarsSetRequest {
            user_id: user.id,
            starred: input.starred,
            items: input.items,
        })
        .await?;
    Ok(Json(Empty {}))
}
async fn stars_contains(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<StarsContainsBody>,
) -> Result<Json<StarsContainsResponse>, WebError> {
    Ok(Json(StarsContainsResponse {
        starred: state.library.stars_contains(user.id, input.items).await?,
    }))
}
async fn ratings(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    query: PageQuery,
) -> Result<Json<PageResponse<RatingItem>>, WebError> {
    Ok(Json(page(state.library.ratings(user.id).await?, &query)))
}
async fn set_rating(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<RatingBody>,
) -> Result<Json<Empty>, WebError> {
    state
        .library
        .set_rating(RatingsSetRequest {
            user_id: user.id,
            track_id: input.track_id,
            rating: input.rating,
        })
        .await?;
    Ok(Json(Empty {}))
}
async fn queue(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
) -> Result<Json<QueueGetResponse>, WebError> {
    Ok(Json(QueueGetResponse {
        queue: state.library.queue(user.id).await?,
    }))
}
async fn patch_queue_position(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<QueuePositionBody>,
) -> Result<Json<QueuePositionResponse>, WebError> {
    Ok(Json(QueuePositionResponse {
        updated: state
            .library
            .update_queue_position(
                user.id,
                input.current_id,
                input.position_ms,
                input.changed_by,
            )
            .await?,
    }))
}
async fn put_queue(
    State(state): State<AppState>,
    LoggedInUser(user): LoggedInUser,
    WebJson(input): WebJson<QueueBody>,
) -> Result<Json<Empty>, WebError> {
    state
        .library
        .put_queue(QueuePutRequest {
            user_id: user.id,
            queue: input.queue,
        })
        .await?;
    Ok(Json(Empty {}))
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use http::{Method, Request, StatusCode, header};
    use lxsc_proto::{Track, TrackArtist};
    use serde_json::{Value, json};
    use tower::ServiceExt as _;

    async fn setup() -> (tempfile::TempDir, axum::Router, crate::db::Db) {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::AppState::for_test(dir.path()).await;
        let tracks = [("fx", "1"), ("fx", "2"), ("fy", "1"), ("fy", "2")]
            .into_iter()
            .map(|(platform, key)| Track {
                id: Some(format!("tr-{platform}-{key}")),
                platform: platform.into(),
                key: key.into(),
                name: format!("track-{key}"),
                artists: vec![TrackArtist {
                    name: "artist".into(),
                    id: None,
                }],
                album: None,
                duration_ms: 1000,
                cover: None,
                qualities: Vec::new(),
                extra: Some(json!({"source":"test"})),
            })
            .collect();
        let db = state.db.clone();
        db.cache_catalog_tracks(tracks, crate::db::now_ms())
            .await
            .unwrap();
        (dir, crate::router::router(state), db)
    }
    async fn call(
        app: &axum::Router,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header(header::HOST, "web.test");
        if matches!(
            method,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        ) {
            req = req
                .header(header::ORIGIN, "http://web.test")
                .header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(cookie) = cookie {
            req = req.header(header::COOKIE, cookie);
        }
        let res = app
            .clone()
            .oneshot(
                req.body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    async fn login_as(app: &axum::Router, username: &str, password: &str) -> String {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/web/api/auth/login")
                    .header(header::HOST, "web.test")
                    .header(header::ORIGIN, "http://web.test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"username": username, "password": password}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }
    async fn login(app: &axum::Router) -> String {
        login_as(app, "admin", "test-admin-password").await
    }
    #[tokio::test]
    async fn queue_position_and_stars_contains_routes() {
        let (_dir, app, _) = setup().await;
        let position = json!({"currentId":"tr-fx-1","positionMs":100,"changedBy":"web"});
        assert_eq!(
            call(
                &app,
                Method::PATCH,
                "/web/api/library/queue/position",
                None,
                Some(position.clone())
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(
                &app,
                Method::POST,
                "/web/api/library/stars/contains",
                None,
                Some(json!({"items":[]}))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let cookie = login(&app).await;
        assert_eq!(
            call(
                &app,
                Method::PATCH,
                "/web/api/library/queue/position",
                Some(&cookie),
                Some(position.clone())
            )
            .await
            .1,
            json!({"updated":false})
        );
        let queue = json!({"queue":{"trackIds":["tr-fx-1","tr-fx-2"],"currentId":"tr-fx-1","positionMs":7,"changedAt":1,"changedBy":"web"}});
        assert_eq!(
            call(
                &app,
                Method::PUT,
                "/web/api/library/queue",
                Some(&cookie),
                Some(queue)
            )
            .await
            .0,
            StatusCode::OK
        );
        let mut stale = position.clone();
        stale["currentId"] = json!("stale");
        assert_eq!(
            call(
                &app,
                Method::PATCH,
                "/web/api/library/queue/position",
                Some(&cookie),
                Some(stale)
            )
            .await
            .1,
            json!({"updated":false})
        );
        let mut saved = call(
            &app,
            Method::GET,
            "/web/api/library/queue",
            Some(&cookie),
            None,
        )
        .await
        .1["queue"]
            .clone();
        assert_eq!(saved["positionMs"], 7);
        assert_eq!(
            call(
                &app,
                Method::PATCH,
                "/web/api/library/queue/position",
                Some(&cookie),
                Some(position)
            )
            .await
            .1,
            json!({"updated":true})
        );
        saved = call(
            &app,
            Method::GET,
            "/web/api/library/queue",
            Some(&cookie),
            None,
        )
        .await
        .1["queue"]
            .clone();
        assert_eq!(saved["trackIds"], json!(["tr-fx-1", "tr-fx-2"]));
        assert_eq!(saved["positionMs"], 100);
        let items = json!([
            {"kind":"track","trackId":"tr-fx-1"},
            {"kind":"artist","artist":{"platform":"fx","id":"artist-1","name":"Artist","avatar":null,"albumCount":null}},
            {"kind":"album","album":{"platform":"fx","id":"album-1","name":"Album","artist":"Artist","artistId":"artist-1","cover":null,"publishTime":null}},
            {"kind":"track","trackId":"tr-fx-2"}
        ]);
        call(&app, Method::POST, "/web/api/library/stars", Some(&cookie), Some(json!({"starred":true,"items":[items[0].clone(),items[1].clone(),items[2].clone()]}))).await;
        assert_eq!(
            call(
                &app,
                Method::POST,
                "/web/api/library/stars/contains",
                Some(&cookie),
                Some(json!({"items":items}))
            )
            .await
            .1,
            json!({"starred":[true,true,true,false]})
        );
        let too_many = vec![json!({"kind":"track","trackId":"tr-x"}); 201];
        assert_eq!(
            call(
                &app,
                Method::POST,
                "/web/api/library/stars/contains",
                Some(&cookie),
                Some(json!({"items":too_many}))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn patch_playlist_track_switches_only_the_selected_occurrence() {
        let (_dir, app, db) = setup().await;
        let owner = login(&app).await;
        let (status, _) = call(
            &app,
            Method::POST,
            "/web/api/users",
            Some(&owner),
            Some(json!({"name":"alice","password":"alice-password-1","isAdmin":false})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let reader = login_as(&app, "alice", "alice-password-1").await;
        let original = json!(["tr-fx-1", "tr-fx-2", "tr-fx-1", "tr-fx-1"]);
        let (status, created) = call(
            &app,
            Method::POST,
            "/web/api/library/playlists",
            Some(&owner),
            Some(json!({"name":"重复曲目","public":true,"trackIds":original})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let id = created["playlist"]["id"].as_str().unwrap();
        let revision = created["playlist"]["revision"].as_u64().unwrap();
        let playlist = format!("/web/api/library/playlists/{id}");
        let tracks = format!("{playlist}/tracks");
        let patch = async |cookie: &str, body: Value| {
            call(&app, Method::PATCH, &tracks, Some(cookie), Some(body)).await
        };
        let mut request = json!({"position":2,"expectedTrackId":"tr-fx-1","trackId":"tr-fy-1"});
        assert_eq!(
            patch(&owner, request.clone()).await.0,
            StatusCode::BAD_REQUEST
        );
        request["expectedRevision"] = json!(revision);
        assert_eq!(
            patch(&reader, request.clone()).await.0,
            StatusCode::FORBIDDEN
        );
        for (field, value, expected) in [
            (
                "expectedRevision",
                json!(revision ^ 1),
                StatusCode::CONFLICT,
            ),
            ("expectedTrackId", json!("tr-fx-2"), StatusCode::CONFLICT),
            ("position", json!(4), StatusCode::BAD_REQUEST),
            ("trackId", json!("tr-fx-1"), StatusCode::BAD_REQUEST),
            ("trackId", json!("tr-fy-404"), StatusCode::NOT_FOUND),
        ] {
            let mut invalid = request.clone();
            invalid[field] = value;
            let (status, response) = patch(&owner, invalid).await;
            assert_eq!(status, expected, "{field}: {response}");
        }

        // 其他位置缺少元数据时，仍应只把新曲目从一小时缓存写入长期曲库。
        db.main_write_tx(|tx| {
            tx.execute("DELETE FROM catalog_track_cache WHERE id='tr-fx-2'", [])?;
            tx.execute("DELETE FROM tracks WHERE id='tr-fx-2'", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let (status, changed) = patch(&owner, request).await;
        assert_eq!(status, StatusCode::OK, "{changed}");
        let summary = &changed["playlist"];
        assert_eq!(summary["trackCount"], 4);
        assert_eq!(summary["durationMs"], 3000);
        assert!(summary.get("trackIds").is_none());
        assert_ne!(summary["revision"], revision);

        let same_platform = json!({
            "position": 2,
            "expectedRevision": summary["revision"],
            "expectedTrackId": "tr-fy-1",
            "trackId": "tr-fy-2"
        });
        let (status, replaced) = patch(&owner, same_platform).await;
        assert_eq!(status, StatusCode::OK, "{replaced}");
        assert_ne!(replaced["playlist"]["revision"], summary["revision"]);
        let (status, detail) = call(&app, Method::GET, &playlist, Some(&owner), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            detail["playlist"]["revision"],
            replaced["playlist"]["revision"]
        );
        assert_eq!(
            detail["playlist"]["trackIds"],
            json!(["tr-fx-1", "tr-fx-2", "tr-fy-2", "tr-fx-1"])
        );
        let (status, history) = call(
            &app,
            Method::GET,
            &format!("{playlist}/history"),
            Some(&owner),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(history["total"], 2);
        assert_eq!(history["items"][0]["revision"], summary["revision"]);
        assert_eq!(
            history["items"][0]["trackIds"],
            json!(["tr-fx-1", "tr-fx-2", "tr-fy-1", "tr-fx-1"])
        );
        assert_eq!(history["items"][1]["revision"], revision);
        assert_eq!(history["items"][1]["trackIds"], original);
    }

    #[tokio::test]
    async fn admin_can_list_filter_create_and_edit_other_users_playlists() {
        let (_dir, app, _) = setup().await;
        let admin_cookie = login(&app).await;

        let (status, created_user) = call(
            &app,
            Method::POST,
            "/web/api/users",
            Some(&admin_cookie),
            Some(json!({"name":"alice","password":"alice-password-1","isAdmin":false})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let alice_id = created_user["user"]["id"].as_i64().unwrap();

        let (status, created_bob) = call(
            &app,
            Method::POST,
            "/web/api/users",
            Some(&admin_cookie),
            Some(json!({"name":"bob","password":"bob-password-123","isAdmin":false})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let bob_id = created_bob["user"]["id"].as_i64().unwrap();

        let alice_cookie = login_as(&app, "alice", "alice-password-1").await;
        let bob_cookie = login_as(&app, "bob", "bob-password-123").await;

        let (status, alice_private) = call(
            &app,
            Method::POST,
            "/web/api/library/playlists",
            Some(&alice_cookie),
            Some(json!({"name":"Alice 私藏","comment":"深夜听","public":false,"trackIds":["tr-fx-1"]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let alice_playlist_id = alice_private["playlist"]["id"].as_str().unwrap().to_owned();

        let (status, _) = call(
            &app,
            Method::POST,
            "/web/api/library/playlists",
            Some(&bob_cookie),
            Some(json!({"name":"Bob 私藏","public":false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // 普通用户禁止请求 scope=all 或其他用户的 ownerId，也不能为他人建歌单。
        assert_eq!(
            call(
                &app,
                Method::GET,
                "/web/api/library/playlists?scope=all",
                Some(&bob_cookie),
                None,
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &app,
                Method::GET,
                &format!("/web/api/library/playlists?ownerId={alice_id}"),
                Some(&bob_cookie),
                None,
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &app,
                Method::POST,
                "/web/api/library/playlists",
                Some(&bob_cookie),
                Some(json!({"name":"越权新建","ownerId":alice_id})),
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &app,
                Method::POST,
                "/web/api/library/playlists",
                Some(&admin_cookie),
                Some(json!({"name":"拒绝 userId","userId":alice_id})),
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(
                &app,
                Method::GET,
                "/web/api/library/playlists?scope=invalid",
                Some(&admin_cookie),
                None,
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );

        // 默认 scope 不把他人私有歌单混入管理员自己的默认列表。
        let (_, default_list) = call(
            &app,
            Method::GET,
            "/web/api/library/playlists",
            Some(&admin_cookie),
            None,
        )
        .await;
        assert_eq!(default_list["total"], 0);

        // scope=all 列出所有用户的私有与公开歌单。
        let (status, all_list) = call(
            &app,
            Method::GET,
            "/web/api/library/playlists?scope=all",
            Some(&admin_cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(all_list["total"], 2);

        // 按 ownerId 与关键词筛选。
        let (_, alice_only) = call(
            &app,
            Method::GET,
            &format!("/web/api/library/playlists?scope=all&ownerId={alice_id}"),
            Some(&admin_cookie),
            None,
        )
        .await;
        assert_eq!(alice_only["total"], 1);
        assert_eq!(alice_only["items"][0]["id"], alice_playlist_id);

        let (_, searched) = call(
            &app,
            Method::GET,
            "/web/api/library/playlists?scope=all&query=bob",
            Some(&admin_cookie),
            None,
        )
        .await;
        assert_eq!(searched["total"], 1);
        assert_eq!(searched["items"][0]["ownerId"], bob_id);

        // 管理员可为其他用户新建歌单、编辑元数据与曲目、导入到该用户。
        let (status, admin_created) = call(
            &app,
            Method::POST,
            "/web/api/library/playlists",
            Some(&admin_cookie),
            Some(json!({"name":"管理员代建","public":false,"ownerId":alice_id})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(admin_created["playlist"]["ownerId"], alice_id);

        let (status, patched) = call(
            &app,
            Method::PATCH,
            &format!("/web/api/library/playlists/{alice_playlist_id}"),
            Some(&admin_cookie),
            Some(json!({"name":"Alice 精选（管理员更新）","public":false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(patched["playlist"]["name"], "Alice 精选（管理员更新）");
        assert_eq!(patched["playlist"]["ownerId"], alice_id);

        let (status, added) = call(
            &app,
            Method::POST,
            &format!("/web/api/library/playlists/{alice_playlist_id}/tracks/add"),
            Some(&admin_cookie),
            Some(json!({"trackIds":["tr-fx-2"],"at":"end"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(added["added"], 1);

        let (status, detail) = call(
            &app,
            Method::GET,
            &format!("/web/api/library/playlists/{alice_playlist_id}"),
            Some(&alice_cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            detail["playlist"]["trackIds"],
            json!(["tr-fx-1", "tr-fx-2"])
        );

        let (status, imported) = call(
            &app,
            Method::POST,
            "/web/api/library/import",
            Some(&admin_cookie),
            Some(json!({"text":"tr-fx-1\ntr-fx-2","name":"代导入歌单","public":false,"ownerId":bob_id})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(imported["playlists"][0]["ownerId"], bob_id);
        assert_eq!(imported["added"], 2);

        // 普通用户不能为其他用户代导入新建歌单。
        assert_eq!(
            call(
                &app,
                Method::POST,
                "/web/api/library/import",
                Some(&bob_cookie),
                Some(json!({"text":"tr-fx-1","name":"越权导入","public":false,"ownerId":alice_id})),
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );

        // scope=mine 仅返回本人歌单，不含其他用户歌单。
        let (_, admin_mine) = call(
            &app,
            Method::GET,
            "/web/api/library/playlists?scope=mine",
            Some(&admin_cookie),
            None,
        )
        .await;
        assert_eq!(admin_mine["total"], 0);

        // 管理员可删除其他用户的私有歌单。
        let (status, _) = call(
            &app,
            Method::DELETE,
            &format!("/web/api/library/playlists/{alice_playlist_id}"),
            Some(&admin_cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            call(
                &app,
                Method::GET,
                &format!("/web/api/library/playlists/{alice_playlist_id}"),
                Some(&alice_cookie),
                None,
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
}
