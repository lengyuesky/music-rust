//! 完整的本地 host.sock 夹具，覆盖协议 8.1–8.8；不建立任何公网连接。

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse as _, Response},
};
use lxsc_plugin_sdk::{HostClient, ServiceContext};
use lxsc_proto::{
    AlbumRef, ArtistRef, ErrorCode, Lyrics, Page, PluginError, Quality, Track, TrackAlbum,
    TrackArtist, host::*,
};
use md5::{Digest as _, Md5};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::TempDir;
use tokio::{net::UnixListener, task::JoinHandle};
use tower::ServiceExt as _;

pub const PASSWORD: &str = "fixture-密码-123456";
pub const TOKEN: &str = "mock-plugin-token";
pub const API_KEY: &str = "fixture-api-key";

#[derive(Clone)]
pub struct Call {
    pub path: String,
    pub body: Value,
    pub request_id: String,
}

pub struct Data {
    pub calls: Vec<Call>,
    pub search_limit: u32,
    pub failed_platforms: Vec<String>,
    pub tracks: Vec<Track>,
    pub artists: Vec<ArtistRef>,
    pub albums: Vec<AlbumRef>,
    pub playlists: BTreeMap<String, Playlist>,
    pub stars: HashMap<i64, Vec<StarListItem>>,
    pub ratings: HashMap<i64, BTreeMap<String, u8>>,
    pub queues: HashMap<i64, Queue>,
    pub reports: Vec<PlaybackReportRequest>,
    pub lyrics: Lyrics,
    pub storage: BTreeMap<String, Value>,
    pub failures: BTreeMap<String, ErrorCode>,
    pub board_loaded: bool,
    pub board_updated: i64,
    pub next_playlist: u64,
}

impl Default for Data {
    fn default() -> Self {
        let tracks = (0..16).map(track).collect::<Vec<_>>();
        let initial = playlist(
            "pl-seed",
            "初始歌单",
            vec![tracks[0].host_id(), tracks[1].host_id()],
            &tracks,
        );
        Self {
            calls: Vec::new(),
            search_limit: 2,
            failed_platforms: vec!["tx".into()],
            tracks,
            artists: (0..8).map(artist).collect(),
            albums: (0..8).map(album).collect(),
            playlists: [(initial.id.clone(), initial)].into_iter().collect(),
            stars: HashMap::new(),
            ratings: HashMap::new(),
            queues: HashMap::new(),
            reports: Vec::new(),
            lyrics: lyrics(),
            storage: BTreeMap::new(),
            failures: BTreeMap::new(),
            board_loaded: false,
            board_updated: 1_700_000_000_000,
            next_playlist: 1,
        }
    }
}

pub fn artist(index: usize) -> ArtistRef {
    ArtistRef {
        platform: "wy".into(),
        id: Some(format!("artist-{}", index + 1)),
        name: format!("歌手 {}", index + 1),
        avatar: Some(format!("https://cover.invalid/artist-{index}")),
        album_count: Some(10 + index as u64),
    }
}

pub fn album(index: usize) -> AlbumRef {
    AlbumRef {
        platform: "wy".into(),
        id: Some(format!("album-{index}")),
        name: format!("专辑 {index}"),
        artist: format!("歌手 {}", index % 4 + 1),
        artist_id: Some(format!("artist-{}", index % 4 + 1)),
        cover: Some(format!("https://cover.invalid/album-{index}")),
        publish_time: Some(1_600_000_000_000 + index as i64 * 100_000),
        track_count: Some(2),
    }
}

pub fn track(index: usize) -> Track {
    Track {
        id: Some(format!("tr-wy-song-{index}")),
        platform: "wy".into(),
        key: format!("song-{index}"),
        name: if index == 0 {
            "歌曲<&\"一".into()
        } else {
            format!("歌曲 {index}")
        },
        artists: vec![TrackArtist {
            name: format!("歌手 {}", (index / 2) % 4 + 1),
            id: Some(format!("artist-{}", (index / 2) % 4 + 1)),
        }],
        album: Some(TrackAlbum {
            name: format!("专辑 {}", index / 2),
            id: Some(format!("album-{}", index / 2)),
        }),
        duration_ms: if index == 0 { 1500 } else { 75_999 },
        cover: None,
        qualities: vec![Quality::K128, Quality::K320],
        extra: None,
    }
}

fn user(id: i64) -> User {
    User {
        id,
        name: if id == 1 { "admin" } else { "alice" }.into(),
        is_admin: id == 1,
        quality: Quality::Flac,
        created_at: 1_700_000_000_000,
        credential_version: "credential-v1".into(),
    }
}

fn revision(ids: &[String]) -> u64 {
    let digest = Sha256::digest(serde_json::to_vec(ids).unwrap());
    u64::from_be_bytes(digest[..8].try_into().unwrap()) >> 11
}

fn playlist(id: &str, name: &str, ids: Vec<String>, tracks: &[Track]) -> Playlist {
    let duration = ids
        .iter()
        .filter_map(|id| tracks.iter().find(|track| track.host_id() == *id))
        .map(|track| track.duration_ms)
        .sum();
    Playlist {
        id: id.into(),
        owner_id: 1,
        owner_name: "admin".into(),
        name: name.into(),
        comment: None,
        public: true,
        cover_id: None,
        track_count: ids.len() as u64,
        duration_ms: duration,
        created_at: 1_700_000_000_000,
        updated_at: 1_700_000_000_000,
        revision: revision(&ids),
        track_ids: Some(ids),
    }
}

fn refresh(playlist: &mut Playlist, tracks: &[Track]) {
    let ids = playlist.track_ids.as_deref().unwrap_or_default();
    playlist.track_count = ids.len() as u64;
    playlist.duration_ms = ids
        .iter()
        .filter_map(|id| tracks.iter().find(|track| track.host_id() == *id))
        .map(|track| track.duration_ms)
        .sum();
    playlist.revision = revision(ids);
    playlist.updated_at += 1_000;
}

pub struct Fixture {
    pub data: Arc<Mutex<Data>>,
    pub app: Router,
    pub host: HostClient,
    task: JoinHandle<()>,
    _directory: TempDir,
}

impl Fixture {
    pub async fn new() -> Self {
        let directory = tempfile::Builder::new()
            .prefix("sub-mock-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = directory.path().join("host.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let data = Arc::new(Mutex::new(Data::default()));
        let app = Router::new().fallback(mock).with_state(data.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let host = HostClient::new(&socket, TOKEN).unwrap();
        Self {
            app: lxsc_plugin_subsonic::router(host.clone()),
            host,
            data,
            task,
            _directory: directory,
        }
    }

    pub fn calls(&self, path: &str) -> Vec<Call> {
        self.data
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.path == path)
            .cloned()
            .collect()
    }

    pub async fn get(&self, endpoint: &str, extra: &[(&str, &str)]) -> Output {
        let mut pairs = vec![
            ("u", "admin"),
            ("p", PASSWORD),
            ("f", "json"),
            ("c", "Amcfy"),
        ];
        pairs.extend_from_slice(extra);
        self.request(Method::GET, endpoint, &pairs, &[]).await
    }

    pub async fn request(
        &self,
        method: Method,
        endpoint: &str,
        query: &[(&str, &str)],
        form: &[(&str, &str)],
    ) -> Output {
        let encode = |pairs: &[(&str, &str)]| {
            url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs.iter().copied())
                .finish()
        };
        let query = encode(query);
        let uri = format!("/rest/{endpoint}?{query}");
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(encode(form)))
            .unwrap();
        request.extensions_mut().insert(ServiceContext {
            mount: "/subsonic".into(),
            origin: "https://music.invalid".into(),
            client_ip: "127.0.0.1".parse().unwrap(),
            secure: true,
            request_id: "req-subsonic-test".into(),
        });
        let response =
            tokio::time::timeout(Duration::from_secs(10), self.app.clone().oneshot(request))
                .await
                .unwrap()
                .unwrap();
        let (parts, body) = response.into_parts();
        Output {
            status: parts.status,
            headers: parts.headers,
            body: to_bytes(body, 16 * 1024 * 1024).await.unwrap().to_vec(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct Output {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}
impl Output {
    pub fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
    pub fn root(&self) -> Value {
        let value: Value = serde_json::from_slice(&self.body).unwrap();
        value["subsonic-response"].clone()
    }
    pub fn ok(&self) -> Value {
        let root = self.root();
        assert_eq!(root["status"], "ok", "{}", self.text());
        root
    }
    pub fn error(&self, code: u16) {
        let root = self.root();
        assert_eq!(root["status"], "failed");
        assert_eq!(root["error"]["code"], code);
    }
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, PluginError> {
    serde_json::from_value(value.clone())
        .map_err(|_| PluginError::new(ErrorCode::BadRequest, "mock 收到不符合契约的请求类型"))
}
fn value<T: Serialize>(item: T) -> Value {
    serde_json::to_value(item).unwrap()
}
fn fail(code: ErrorCode) -> PluginError {
    PluginError::new(code, "本地测试宿主错误")
}
fn window<T: Clone>(items: &[T], page: u32, limit: u32) -> Vec<T> {
    let start = ((page.max(1) - 1) as usize)
        .saturating_mul(limit as usize)
        .min(items.len());
    items[start..start.saturating_add(limit as usize).min(items.len())].to_vec()
}
fn permitted(playlist: &Playlist, user_id: i64, write: bool) -> Result<(), PluginError> {
    if user_id == 1 || user_id == playlist.owner_id || (!write && playlist.public) {
        Ok(())
    } else {
        Err(fail(ErrorCode::Forbidden))
    }
}
fn media_error(id: &str) -> Option<PluginError> {
    let code = match id {
        "tr-wy-not-found" => ErrorCode::NotFound,
        "tr-wy-busy" => ErrorCode::Busy,
        "tr-wy-unavailable" => ErrorCode::Unavailable,
        "tr-wy-range" => ErrorCode::RangeNotSatisfiable,
        _ => return None,
    };
    let mut error = fail(code);
    error.retry_after_ms = Some(1_501);
    Some(error)
}

async fn mock(State(data): State<Arc<Mutex<Data>>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if parts
        .headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        != Some(&format!("Bearer {TOKEN}"))
    {
        return error(fail(ErrorCode::Unauthorized));
    }
    let request_id = parts
        .headers
        .get(lxsc_proto::header::REQUEST_ID)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if request_id.is_empty() {
        return error(fail(ErrorCode::BadRequest));
    }
    let Some(path) = parts.uri.path().strip_prefix("/v1/host/") else {
        return error(fail(ErrorCode::NotFound));
    };
    let bytes = to_bytes(body, 8 * 1024 * 1024).await.unwrap();
    let body = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return error(fail(ErrorCode::BadRequest)),
        }
    };
    let mut data = data.lock().unwrap();
    data.calls.push(Call {
        path: path.into(),
        body: body.clone(),
        request_id,
    });
    if let Some(code) = data.failures.get(path) {
        return error(fail(code.clone()));
    }
    match evaluate(&mut data, path, body) {
        Ok(value) => Json(value).into_response(),
        Err(failure) => error(failure),
    }
}

fn error(failure: PluginError) -> Response {
    let status = StatusCode::from_u16(if failure.code == ErrorCode::Unavailable {
        502
    } else {
        failure.code.http_status()
    })
    .unwrap();
    (status, Json(json!({"error": failure}))).into_response()
}

fn evaluate(data: &mut Data, path: &str, body: Value) -> Result<Value, PluginError> {
    Ok(match path {
        "info" => value(InfoResponse {
            version: "9.8.7".into(),
            protocol: 1,
            server_id: "0123456789abcdef0123456789abcdef".into(),
            server_name: "测试宿主".into(),
        }),
        "settings" => value(SettingsResponse {
            default_quality: Quality::Flac,
            search_limit: data.search_limit,
            public_playlists: true,
            platforms: vec![PlatformInfo {
                id: "wy".into(),
                name: "网易云".into(),
            }],
        }),
        "auth/verify" => {
            let request: AuthVerifyRequest = decode(&body)?;
            let username = match &request {
                AuthVerifyRequest::Password { username, .. }
                | AuthVerifyRequest::SubsonicToken { username, .. }
                | AuthVerifyRequest::Sha256 { username, .. } => username.as_str(),
                AuthVerifyRequest::ApiKey { .. } => "admin",
            }
            .to_owned();
            if username == "limited" {
                let mut failure = fail(ErrorCode::RateLimited);
                failure.retry_after_ms = Some(1_501);
                return Err(failure);
            }
            if !matches!(username.as_str(), "admin" | "alice") {
                return Err(fail(ErrorCode::WrongCredentials));
            }
            let valid = match request {
                AuthVerifyRequest::Password { password, .. } => password == PASSWORD,
                AuthVerifyRequest::SubsonicToken { token, salt, .. } => token.eq_ignore_ascii_case(
                    &hex::encode(Md5::digest(format!("{PASSWORD}{salt}").as_bytes())),
                ),
                AuthVerifyRequest::Sha256 { digest, .. } => {
                    digest.eq_ignore_ascii_case(&hex::encode(Sha256::digest(PASSWORD.as_bytes())))
                }
                AuthVerifyRequest::ApiKey { api_key } => api_key == API_KEY,
            };
            if !valid {
                return Err(fail(ErrorCode::WrongCredentials));
            }
            value(UserResponse {
                user: user(if username == "admin" { 1 } else { 2 }),
            })
        }
        "users/get" => {
            let request: UserIdRequest = decode(&body)?;
            if !matches!(request.user_id, 1 | 2) {
                return Err(fail(ErrorCode::NotFound));
            }
            value(UserResponse {
                user: user(request.user_id),
            })
        }
        "users/list" => {
            let _: Empty = decode(&body)?;
            value(Items {
                items: vec![user(1), user(2)],
            })
        }
        "catalog/track" => {
            let request: CatalogTrackRequest = decode(&body)?;
            let track = data
                .tracks
                .iter()
                .find(|track| track.host_id() == request.id)
                .ok_or_else(|| fail(ErrorCode::NotFound))?;
            value(CatalogTrackResponse {
                track: track.clone(),
            })
        }
        "catalog/tracks" => {
            let request: CatalogTracksRequest = decode(&body)?;
            value(Items {
                items: request
                    .ids
                    .iter()
                    .filter_map(|id| {
                        data.tracks
                            .iter()
                            .find(|track| track.host_id() == *id)
                            .cloned()
                    })
                    .collect::<Vec<_>>(),
            })
        }
        "catalog/search/tracks" => {
            let request: CatalogSearchTracksRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            if request.query == "故障" {
                return Err(fail(ErrorCode::Unavailable));
            }
            let limit = if request.query == "短页仍有后续" {
                request.limit.min(2)
            } else {
                request.limit
            };
            let items = window(&data.tracks, request.page, limit);
            if request.query == "旧版短页" {
                return Ok(json!({"items": items, "failed": data.failed_platforms}));
            }
            value(CatalogSearchTracksResponse {
                items,
                failed: data.failed_platforms.clone(),
                has_more: Some(request.page * limit < data.tracks.len() as u32),
            })
        }
        "catalog/search/artists" => {
            let request: CatalogSearchRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            if matches!(request.query.as_str(), "故障" | "半失败") {
                return Err(fail(ErrorCode::Unavailable));
            }
            value(Page {
                items: window(&data.artists, request.page, request.limit),
                total: Some(data.artists.len() as u64),
                has_more: request.page * request.limit < data.artists.len() as u32,
            })
        }
        "catalog/search/albums" => {
            let request: CatalogSearchRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            if request.query == "故障" {
                return Err(fail(ErrorCode::Unavailable));
            }
            value(Page {
                items: window(&data.albums, request.page, request.limit),
                total: Some(data.albums.len() as u64),
                has_more: request.page * request.limit < data.albums.len() as u32,
            })
        }
        "catalog/artist" => {
            let request: ArtistRequest = decode(&body)?;
            value(ArtistResponse {
                artist: request.artist,
                description: Some("测试歌手简介<&>".into()),
                track_count: Some(4),
            })
        }
        "catalog/artist/albums" => {
            let request: CatalogArtistAlbumsRequest = decode(&body)?;
            let albums = data
                .albums
                .iter()
                .filter(|album| album.artist == request.artist.name)
                .cloned()
                .collect::<Vec<_>>();
            value(Page {
                items: window(&albums, request.page, 50),
                total: Some(albums.len() as u64),
                has_more: request.page as usize * 50 < albums.len(),
            })
        }
        "catalog/artist/tracks" => {
            let request: CatalogArtistTracksRequest = decode(&body)?;
            value(Items {
                items: data
                    .tracks
                    .iter()
                    .filter(|track| {
                        track
                            .artists
                            .iter()
                            .any(|artist| artist.name == request.artist.name)
                    })
                    .take(request.limit as usize)
                    .cloned()
                    .collect::<Vec<_>>(),
            })
        }
        "catalog/album" => {
            let request: AlbumRequest = decode(&body)?;
            let items = data
                .tracks
                .iter()
                .filter(|track| {
                    track
                        .album
                        .as_ref()
                        .is_some_and(|album| album.id == request.album.id)
                })
                .cloned()
                .collect::<Vec<_>>();
            value(AlbumResponse {
                album: request.album,
                items,
            })
        }
        "catalog/boards" => {
            let request: CatalogBoardsRequest = decode(&body)?;
            let items = if request
                .platform
                .as_deref()
                .is_none_or(|platform| platform == "wy")
            {
                vec![board(data)]
            } else {
                Vec::new()
            };
            value(Items { items })
        }
        "catalog/board" => {
            let request: CatalogBoardRequest = decode(&body)?;
            if request.id == "lb-wy-unavailable" {
                return Err(fail(ErrorCode::Unavailable));
            }
            if request.id != "lb-wy-hot" {
                return Err(fail(ErrorCode::NotFound));
            }
            data.board_loaded = true;
            value(CatalogBoardResponse {
                board: board(data),
                items: data.tracks[..2].to_vec(),
            })
        }
        "catalog/songlist-tags" => {
            let request: CatalogSonglistTagsRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            value(lxsc_proto::platform::SonglistTagsResponse::default())
        }
        "catalog/songlists" => {
            let request: CatalogSonglistsRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            value(lxsc_proto::Page {
                items: vec![lxsc_proto::platform::SonglistSummary {
                    id: "remote".into(),
                    name: "在线歌单".into(),
                    cover: None,
                    author: Some("歌单作者".into()),
                    description: Some("简介".into()),
                    play_count: Some(100),
                }],
                total: Some(1),
                has_more: false,
            })
        }
        "catalog/songlist" => {
            let request: CatalogSonglistRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            value(lxsc_proto::platform::SonglistResponse {
                page: Page {
                    items: window(&data.tracks[..4], request.page, 2),
                    total: Some(4),
                    has_more: request.page < 2,
                },
                info: lxsc_proto::platform::SonglistInfo {
                    name: "在线歌单".into(),
                    cover: None,
                    author: Some("作者".into()),
                    description: Some("简介".into()),
                },
                page_size: 2,
            })
        }
        "catalog/lyric" => {
            let request: CatalogLyricRequest = decode(&body)?;
            if request.track_id == "tr-wy-not-found" {
                return Err(fail(ErrorCode::NotFound));
            }
            value(data.lyrics.clone())
        }
        "catalog/lyric/find" => {
            let _: CatalogLyricFindRequest = decode(&body)?;
            value(CatalogLyricFindResponse {
                track: data.tracks[0].clone(),
                lyrics: data.lyrics.clone(),
            })
        }
        "library/tracks" => {
            let _: UserIdRequest = decode(&body)?;
            value(IdsResponse {
                ids: data.tracks[..6].iter().map(Track::host_id).collect(),
            })
        }
        "library/contains" => {
            let request: LibraryContainsRequest = decode(&body)?;
            value(IdsResponse {
                ids: request
                    .track_ids
                    .into_iter()
                    .filter(|id| data.tracks[..6].iter().any(|track| track.host_id() == *id))
                    .collect(),
            })
        }
        "library/search" => {
            let request: LibrarySearchRequest = decode(&body)?;
            if request.limit > 1_000 {
                return Err(fail(ErrorCode::BadRequest));
            }
            let matching = data
                .tracks
                .iter()
                .filter(|track| {
                    request.query.is_empty()
                        || track.name.contains(&request.query)
                        || track
                            .artists
                            .iter()
                            .any(|artist| artist.name.contains(&request.query))
                })
                .cloned()
                .collect::<Vec<_>>();
            let start = (request.offset as usize).min(matching.len());
            value(Items {
                items: matching[start
                    ..start
                        .saturating_add(request.limit as usize)
                        .min(matching.len())]
                    .to_vec(),
            })
        }
        "playlists/list" => {
            let request: UserIdRequest = decode(&body)?;
            value(Items {
                items: data
                    .playlists
                    .values()
                    .filter(|playlist| {
                        playlist.owner_id == request.user_id
                            || playlist.public
                            || request.user_id == 1
                    })
                    .cloned()
                    .map(|mut playlist| {
                        playlist.track_ids = None;
                        playlist
                    })
                    .collect::<Vec<_>>(),
            })
        }
        "playlists/get" => {
            let request: UserPlaylistRequest = decode(&body)?;
            let playlist = data
                .playlists
                .get(&request.id)
                .ok_or_else(|| fail(ErrorCode::NotFound))?;
            permitted(playlist, request.user_id, false)?;
            value(PlaylistResponse {
                playlist: playlist.clone(),
            })
        }
        "playlists/create" => {
            let request: PlaylistsCreateRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::LimitExceeded))?;
            let id = format!("pl-created-{}", data.next_playlist);
            data.next_playlist += 1;
            let mut playlist = playlist(
                &id,
                &request.name,
                request.track_ids.unwrap_or_default(),
                &data.tracks,
            );
            playlist.owner_id = request.user_id;
            playlist.owner_name = user(request.user_id).name;
            playlist.comment = request.comment;
            playlist.public = request.public.unwrap_or(true);
            playlist.cover_id = request.cover_id;
            data.playlists.insert(id, playlist.clone());
            value(PlaylistResponse { playlist })
        }
        "playlists/update" => {
            let request: PlaylistsUpdateRequest = decode(&body)?;
            let playlist = data
                .playlists
                .get_mut(&request.id)
                .ok_or_else(|| fail(ErrorCode::NotFound))?;
            permitted(playlist, request.user_id, true)?;
            if let Some(name) = request.name {
                playlist.name = name;
            }
            if let Some(comment) = request.comment {
                playlist.comment = Some(comment);
            }
            if let Some(public) = request.public {
                playlist.public = public;
            }
            if let Some(cover) = request.cover_id {
                playlist.cover_id = (!cover.is_empty()).then_some(cover);
            }
            refresh(playlist, &data.tracks);
            value(PlaylistResponse {
                playlist: playlist.clone(),
            })
        }
        "playlists/tracks/replace" => {
            let request: PlaylistsTracksReplaceRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::LimitExceeded))?;
            let playlist = data
                .playlists
                .get_mut(&request.id)
                .ok_or_else(|| fail(ErrorCode::NotFound))?;
            permitted(playlist, request.user_id, true)?;
            if request
                .expected_revision
                .is_some_and(|revision| revision != playlist.revision)
            {
                return Err(fail(ErrorCode::Conflict));
            }
            playlist.track_ids = Some(request.track_ids);
            refresh(playlist, &data.tracks);
            value(PlaylistResponse {
                playlist: playlist.clone(),
            })
        }
        "playlists/tracks/add" => {
            let request: PlaylistsTracksAddRequest = decode(&body)?;
            let playlist = data
                .playlists
                .get_mut(&request.id)
                .ok_or_else(|| fail(ErrorCode::NotFound))?;
            permitted(playlist, request.user_id, true)?;
            let ids = playlist.track_ids.get_or_insert_with(Vec::new);
            let added = request
                .track_ids
                .into_iter()
                .filter(|id| !ids.contains(id))
                .collect::<Vec<_>>();
            let count = added.len();
            if request.at == PlaylistInsertAt::Start {
                ids.splice(0..0, added);
            } else {
                ids.extend(added);
            }
            refresh(playlist, &data.tracks);
            value(PlaylistsTracksAddResponse {
                added: count as u32,
            })
        }
        "playlists/tracks/remove" => {
            let request: PlaylistsTracksRemoveRequest = decode(&body)?;
            let playlist = data
                .playlists
                .get_mut(&request.id)
                .ok_or_else(|| fail(ErrorCode::NotFound))?;
            permitted(playlist, request.user_id, true)?;
            let ids = playlist.track_ids.get_or_insert_with(Vec::new);
            let before = ids.len();
            ids.retain(|id| !request.track_ids.contains(id));
            let removed = before - ids.len();
            refresh(playlist, &data.tracks);
            value(PlaylistsTracksRemoveResponse {
                removed: removed as u32,
            })
        }
        "playlists/delete" => {
            let request: UserPlaylistRequest = decode(&body)?;
            if let Some(playlist) = data.playlists.get(&request.id) {
                permitted(playlist, request.user_id, true)?;
            }
            data.playlists.remove(&request.id);
            json!({})
        }
        "playlists/cover/put" => {
            let request: PlaylistsCoverPutRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            value(PlaylistsCoverPutResponse {
                cover_id: "fixture-cover".into(),
            })
        }
        "stars/set" => {
            let request: StarsSetRequest = decode(&body)?;
            let stars = data.stars.entry(request.user_id).or_default();
            for item in request.items {
                stars.retain(|entry| entry.item != item);
                if request.starred {
                    stars.push(StarListItem {
                        item,
                        created_at: 1_700_000_000_000,
                    });
                }
            }
            json!({})
        }
        "stars/list" => {
            let request: StarsListRequest = decode(&body)?;
            value(Items {
                items: data
                    .stars
                    .get(&request.user_id)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|entry| {
                        request.kind.is_none_or(|kind| {
                            matches!(
                                (&entry.item, kind),
                                (StarItem::Artist { .. }, StarKind::Artist)
                                    | (StarItem::Album { .. }, StarKind::Album)
                                    | (StarItem::Track { .. }, StarKind::Track)
                            )
                        })
                    })
                    .collect::<Vec<_>>(),
            })
        }
        "ratings/set" => {
            let request: RatingsSetRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            let ratings = data.ratings.entry(request.user_id).or_default();
            if request.rating == 0 {
                ratings.remove(&request.track_id);
            } else {
                ratings.insert(request.track_id, request.rating);
            }
            json!({})
        }
        "ratings/list" => {
            let request: UserIdRequest = decode(&body)?;
            value(Items {
                items: data
                    .ratings
                    .get(&request.user_id)
                    .into_iter()
                    .flatten()
                    .map(|(track_id, rating)| RatingItem {
                        track_id: track_id.clone(),
                        rating: *rating,
                    })
                    .collect::<Vec<_>>(),
            })
        }
        "queue/get" => {
            let request: UserIdRequest = decode(&body)?;
            value(QueueGetResponse {
                queue: data.queues.get(&request.user_id).cloned(),
            })
        }
        "queue/put" => {
            let request: QueuePutRequest = decode(&body)?;
            data.queues.insert(request.user_id, request.queue);
            json!({})
        }
        "playback/report" => {
            let request: PlaybackReportRequest = decode(&body)?;
            data.reports.push(request);
            json!({})
        }
        "playback/now-playing" => {
            let _: Empty = decode(&body)?;
            value(Items {
                items: data
                    .reports
                    .iter()
                    .filter(|report| report.event == PlaybackEvent::Started)
                    .map(|report| NowPlayingItem {
                        user_name: user(report.user_id).name,
                        track_id: report.track_id.clone(),
                        client: report.client.clone(),
                        updated_at: 1_700_000_000_000,
                    })
                    .collect::<Vec<_>>(),
            })
        }
        "history/recent" | "history/frequent" => {
            let request: HistoryRequest = decode(&body)?;
            value(IdsResponse {
                ids: data.tracks[..6]
                    .iter()
                    .rev()
                    .take(request.limit as usize)
                    .map(Track::host_id)
                    .collect(),
            })
        }
        "playback/prepare" => {
            let request: PlaybackPrepareRequest = decode(&body)?;
            if let Some(error) = media_error(&request.track_id) {
                return Err(error);
            }
            let track = data
                .tracks
                .iter()
                .find(|track| track.host_id() == request.track_id)
                .cloned()
                .ok_or_else(|| fail(ErrorCode::NotFound))?;
            let quality = request.quality.unwrap_or(user(request.user_id).quality);
            value(PlaybackPrepareResponse {
                ticket: "audio-ticket".into(),
                track,
                media: PlaybackMedia {
                    delivery: MediaDelivery::Proxy,
                    quality,
                    content_type: if quality.rank() > 3 {
                        "audio/flac"
                    } else {
                        "audio/mpeg"
                    }
                    .into(),
                    length: Some(12_345),
                    etag: Some("\"fixture\"".into()),
                    last_modified: None,
                    digest: "fixture-digest".into(),
                },
            })
        }
        "cover/prepare" => {
            let request: CoverPrepareRequest = decode(&body)?;
            if let CoverTarget::Track { track_id } = &request.target
                && let Some(error) = media_error(track_id)
            {
                return Err(error);
            }
            value(CoverPrepareResponse {
                ticket: "cover-ticket".into(),
            })
        }
        "storage/get" => {
            let request: StorageGetRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            value(StorageGetResponse {
                items: request
                    .keys
                    .into_iter()
                    .filter_map(|key| data.storage.get(&key).cloned().map(|value| (key, value)))
                    .collect(),
            })
        }
        "storage/put" => {
            let request: StoragePutRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::LimitExceeded))?;
            for item in request.items {
                if item.ttl_ms == Some(0) {
                    data.storage.remove(&item.key);
                } else {
                    data.storage.insert(item.key, item.value);
                }
            }
            json!({})
        }
        "storage/delete" => {
            let request: StorageDeleteRequest = decode(&body)?;
            request
                .validate()
                .map_err(|_| fail(ErrorCode::BadRequest))?;
            for key in request.keys {
                data.storage.remove(&key);
            }
            json!({})
        }
        "storage/list" => {
            let request: StorageListRequest = decode(&body)?;
            let mut items = data
                .storage
                .iter()
                .filter(|(key, _)| {
                    key.starts_with(&request.prefix)
                        && request.cursor.as_ref().is_none_or(|cursor| *key > cursor)
                })
                .map(|(key, value)| StorageItem {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect::<Vec<_>>();
            let more = items.len() > request.limit as usize;
            items.truncate(request.limit.min(256) as usize);
            let next_cursor = more.then(|| items.last().unwrap().key.clone());
            value(StorageListResponse { items, next_cursor })
        }
        _ => return Err(fail(ErrorCode::Unsupported)),
    })
}

fn lyrics() -> Lyrics {
    Lyrics {
        lyric: "[offset:500]\n说明不应混入同步行\n[00:01.50][00:03.20]第一行<&>\n[00:04.001]第二行"
            .into(),
        tlyric: Some("[00:01.50]First line".into()),
        rlyric: Some("[00:01.50]dai ichi".into()),
        lxlyric: None,
    }
}
fn board(data: &Data) -> Board {
    Board {
        id: "lb-wy-hot".into(),
        platform: "wy".into(),
        name: "热榜".into(),
        track_count: if data.board_loaded { 2 } else { 1 },
        duration_ms: if data.board_loaded {
            data.tracks[..2].iter().map(|track| track.duration_ms).sum()
        } else {
            0
        },
        updated_at: if data.board_loaded {
            data.board_updated
        } else {
            0
        },
    }
}
