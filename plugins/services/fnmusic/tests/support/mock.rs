//! 完整的本地 host.sock 夹具：协议 8.1–8.8，无网络、无真实音频字节。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Cursor,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use lxsc_proto::{
    ErrorCode, PluginError, Quality, Track, TrackAlbum, TrackArtist, header, host::*,
};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    net::UnixListener,
    process::{Child, Command},
    task::JoinHandle,
    time::{sleep, timeout},
};

pub const TOKEN: &str = "fnmusic-local-mock-token";
pub const PASSWORD: &str = "synthetic-password-12";
pub const SERVER_ID: &str = "0123456789abcdef0123456789abcdef";
pub const ORIGIN: &str = "https://music.invalid";

pub fn track(key: &str, remote: bool) -> Track {
    let artist = if remote {
        "远程歌手"
    } else {
        "本地歌手"
    };
    let group = if remote { "remote" } else { "local" };
    Track {
        id: Some(format!("tr-fa-{key}")),
        platform: "fa".into(),
        key: key.into(),
        name: format!("{}测试曲目{key}", if remote { "远程" } else { "本地" }),
        artists: vec![TrackArtist {
            name: artist.into(),
            id: Some(format!("{group}-artist")),
        }],
        album: Some(TrackAlbum {
            name: format!("{group}测试专辑"),
            id: Some(format!("{group}-album")),
        }),
        duration_ms: 120_234,
        cover: None,
        qualities: vec![Quality::K320],
        extra: None,
    }
}

pub fn picture() -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(4, 3)
        .write_to(&mut output, ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

fn user(id: i64, name: &str) -> User {
    User {
        id,
        name: name.into(),
        is_admin: id == 3,
        quality: Quality::K320,
        created_at: 1700000000000,
        credential_version: "v1".into(),
    }
}

fn playlist(id: &str, owner_id: i64, public: bool, ids: Vec<String>) -> Playlist {
    Playlist {
        id: id.into(),
        owner_id,
        owner_name: if owner_id == 1 { "alice" } else { "bob" }.into(),
        name: id.into(),
        comment: Some("测试备注".into()),
        public,
        cover_id: None,
        track_count: ids.len() as u64,
        duration_ms: ids.len() as u64 * 120_234,
        created_at: 1700000000000,
        updated_at: 1700000000000,
        revision: 1,
        track_ids: Some(ids),
    }
}

pub struct Data {
    pub users: HashMap<i64, User>,
    pub tracks: HashMap<String, Track>,
    pub stored: HashSet<String>,
    pub playlists: BTreeMap<String, Playlist>,
    pub stars: HashMap<i64, Vec<StarItem>>,
    pub history: HashMap<i64, Vec<String>>,
    pub storage: BTreeMap<String, Value>,
    pub covers: HashMap<String, (i64, Vec<u8>, String)>,
    pub media: PlaybackMedia,
    pub calls: Vec<(String, Value, String)>,
    pub issued: Vec<String>,
    pub reports: Vec<PlaybackReportRequest>,
    pub fail_search: bool,
    pub search_delay_ms: u64,
    pub remote_artist: lxsc_proto::ArtistRef,
    pub remote_album: lxsc_proto::AlbumRef,
    pub remote_tracks: Vec<Track>,
    pub deleted_users: HashSet<i64>,
    ratings: HashMap<i64, Vec<Value>>,
    queues: HashMap<i64, Value>,
    played: HashSet<(i64, String, String)>,
    serial: u64,
}

impl Default for Data {
    fn default() -> Self {
        let users = [
            (1, user(1, "alice")),
            (2, user(2, "bob")),
            (3, user(3, "admin")),
        ]
        .into_iter()
        .collect();
        let tracks: HashMap<_, _> = [
            track("local-1", false),
            track("local-2", false),
            track("local-3", false),
            track("remote-1", true),
            track("remote-2", true),
        ]
        .into_iter()
        .map(|track| (track.host_id(), track))
        .collect();
        let playlists = [
            playlist("pl-alice", 1, false, vec!["tr-fa-local-1".into()]),
            playlist("pl-bob", 2, false, vec!["tr-fa-local-2".into()]),
            playlist("pl-public", 2, true, vec!["tr-fa-local-3".into()]),
        ]
        .into_iter()
        .map(|playlist| (playlist.id.clone(), playlist))
        .collect();
        Self {
            users,
            tracks,
            playlists,
            stored: ["tr-fa-local-1", "tr-fa-local-2", "tr-fa-local-3"]
                .into_iter()
                .map(String::from)
                .collect(),
            stars: HashMap::new(),
            history: HashMap::new(),
            storage: BTreeMap::new(),
            covers: HashMap::new(),
            media: PlaybackMedia {
                delivery: MediaDelivery::Proxy,
                quality: Quality::K320,
                content_type: "audio/flac".into(),
                length: Some(1000),
                etag: Some("\"file-v1\"".into()),
                last_modified: Some("Sun, 27 Oct 2024 03:33:20 GMT".into()),
                digest: "digest-v1".into(),
            },
            calls: vec![],
            issued: vec![],
            reports: vec![],
            fail_search: false,
            deleted_users: HashSet::new(),
            ratings: HashMap::new(),
            queues: HashMap::new(),
            played: HashSet::new(),
            serial: 10,
            search_delay_ms: 0,
            remote_artist: remote_artist(),
            remote_album: remote_album(),
            remote_tracks: vec![track("remote-1", true), track("remote-2", true)],
        }
    }
}

fn remote_artist() -> lxsc_proto::ArtistRef {
    lxsc_proto::ArtistRef {
        platform: "fa".into(),
        id: Some("remote-artist".into()),
        name: "远程歌手".into(),
        avatar: None,
        album_count: Some(1),
    }
}
fn remote_album() -> lxsc_proto::AlbumRef {
    lxsc_proto::AlbumRef {
        platform: "fa".into(),
        id: Some("remote-album".into()),
        name: "remote测试专辑".into(),
        artist: "远程歌手".into(),
        artist_id: Some("remote-artist".into()),
        cover: None,
        publish_time: None,
        track_count: Some(2),
    }
}

fn allowed(
    data: &Data,
    user: i64,
    id: &str,
    write: bool,
) -> std::result::Result<Playlist, ErrorCode> {
    let playlist = data.playlists.get(id).cloned().ok_or(ErrorCode::NotFound)?;
    if playlist.owner_id != user
        && !data.users.get(&user).is_some_and(|user| user.is_admin)
        && (write || !playlist.public)
    {
        return Err(ErrorCode::Forbidden);
    }
    Ok(playlist)
}
fn ids_for(data: &Data, user: i64) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(stars) = data.stars.get(&user) {
        ids.extend(stars.iter().filter_map(|item| match item {
            StarItem::Track { track_id } => Some(track_id.clone()),
            _ => None,
        }));
    }
    for playlist in data
        .playlists
        .values()
        .filter(|playlist| playlist.owner_id == user || playlist.public)
    {
        ids.extend(playlist.track_ids.clone().unwrap_or_default());
    }
    ids.extend(data.history.get(&user).cloned().unwrap_or_default());
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ids
}
fn strings(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|value| value.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}
fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
fn error(code: ErrorCode) -> Response {
    let mut error = PluginError::new(code.clone(), "模拟宿主拒绝请求");
    if code == ErrorCode::RateLimited {
        error.retry_after_ms = Some(1501);
    }
    (
        StatusCode::from_u16(code.http_status()).unwrap(),
        Json(lxsc_proto::ErrorResponse { error }),
    )
        .into_response()
}
fn update_tracks(playlist: &mut Playlist, ids: Vec<String>) {
    if playlist.track_ids.as_ref() != Some(&ids) {
        playlist.revision += 1;
        playlist.updated_at += 1;
    }
    playlist.track_count = ids.len() as u64;
    playlist.duration_ms = ids.len() as u64 * 120_234;
    playlist.track_ids = Some(ids);
}

async fn host(State(state): State<Arc<Mutex<Data>>>, request: Request) -> Response {
    assert_eq!(
        request.headers().get("authorization").unwrap(),
        format!("Bearer {TOKEN}").as_str()
    );
    let request_id = request
        .headers()
        .get(header::REQUEST_ID)
        .expect("所有宿主能力调用必须关联客户端请求")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(!request.headers().contains_key("cookie"));
    let path = request
        .uri()
        .path()
        .trim_start_matches("/v1/host/")
        .to_owned();
    let bytes = to_bytes(request.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    if path.starts_with("catalog/search/") {
        let delay = state.lock().unwrap().search_delay_ms;
        sleep(Duration::from_millis(delay)).await;
    }
    let mut data = state.lock().unwrap();
    let mut logged = body.clone();
    if path == "auth/verify" {
        for key in ["password", "digest", "apiKey", "token"] {
            logged.as_object_mut().unwrap().remove(key);
        }
    }
    data.calls.push((path.clone(), logged, request_id));
    let user = body["userId"].as_i64().unwrap_or(1);
    let value = match capability(&mut data, &path, &body, user) {
        Ok(value) => value,
        Err(code) => return error(code),
    };
    Json(value).into_response()
}

fn capability(
    data: &mut Data,
    path: &str,
    body: &Value,
    user: i64,
) -> std::result::Result<Value, ErrorCode> {
    Ok(match path {
        "info" => {
            json!({"version":"mock-host-1","protocol":1,"serverId":SERVER_ID,"serverName":"测试宿主"})
        }
        "settings" => {
            json!({"defaultQuality":"320k","searchLimit":50,"publicPlaylists":true,"platforms":[{"id":"fa","name":"测试平台"}]})
        }
        "auth/verify" => {
            if text(body, "username") == "limited" {
                return Err(ErrorCode::RateLimited);
            }
            let valid = match text(body, "method") {
                "password" => text(body, "password") == PASSWORD,
                "sha256" => text(body, "digest") == hex::encode(Sha256::digest(PASSWORD)),
                "api-key" => text(body, "apiKey") == "mock-api-key",
                "subsonic-token" => true,
                _ => false,
            };
            if !valid {
                return Err(ErrorCode::WrongCredentials);
            }
            let user = data
                .users
                .values()
                .find(|user| {
                    user.name == text(body, "username") || text(body, "method") == "api-key"
                })
                .ok_or(ErrorCode::WrongCredentials)?;
            json!({"user":user})
        }
        "users/get" => {
            if data.deleted_users.contains(&user) {
                return Err(ErrorCode::NotFound);
            }
            json!({"user":data.users.get(&user).ok_or(ErrorCode::NotFound)?})
        }
        "users/list" => json!({"items":data.users.values().collect::<Vec<_>>()}),
        "catalog/track" => {
            let id = text(body, "id");
            if body["localOnly"] == true && !data.stored.contains(id) {
                return Err(ErrorCode::NotFound);
            }
            json!({"track":data.tracks.get(id).ok_or(ErrorCode::NotFound)?})
        }
        "catalog/tracks" => {
            json!({"items":strings(body,"ids").iter().filter_map(|id| data.tracks.get(id)).collect::<Vec<_>>()})
        }
        "catalog/search/tracks" => {
            if data.fail_search {
                return Err(ErrorCode::Upstream);
            }
            let items = if text(body, "query") == "empty" {
                vec![]
            } else {
                data.remote_tracks.clone()
            };
            json!({"items":items,"failed":[]})
        }
        "catalog/search/artists" => {
            if data.fail_search {
                return Err(ErrorCode::Upstream);
            }
            json!({"items":if text(body,"query") == "empty" { vec![] } else { vec![data.remote_artist.clone()] },"total":1,"hasMore":false})
        }
        "catalog/search/albums" => {
            if data.fail_search {
                return Err(ErrorCode::Upstream);
            }
            json!({"items":if text(body,"query") == "empty" { vec![] } else { vec![data.remote_album.clone()] },"total":1,"hasMore":false})
        }
        "catalog/artist" => {
            json!({"artist":body["artist"],"description":"远程歌手简介","trackCount":2})
        }
        "catalog/artist/albums" => json!({"items":[data.remote_album],"total":1,"hasMore":false}),
        "catalog/artist/tracks" => json!({"items":data.remote_tracks}),
        "catalog/album" => json!({"album":body["album"],"items":data.remote_tracks}),
        "catalog/boards" => {
            json!({"items":[{"id":"lb-fa-board-1","platform":"fa","name":"测试榜单","trackCount":2,"durationMs":240468,"updatedAt":1700000000000i64}]})
        }
        "catalog/board" => {
            json!({"board":{"id":"lb-fa-board-1","platform":"fa","name":"测试榜单","trackCount":2,"durationMs":240468,"updatedAt":1700000000000i64},"items":[track("remote-1",true),track("remote-2",true)]})
        }
        "catalog/songlist-tags" => json!({"sorts":[],"hotTags":[],"categories":[]}),
        "catalog/songlists" => {
            json!({"items":[{"id":"songlist-1","name":"测试在线歌单","cover":null,"author":null,"description":null,"playCount":null}],"total":1,"hasMore":false})
        }
        "catalog/songlist" => {
            json!({"items":[track("remote-1",true)],"total":1,"hasMore":false,"pageSize":0,"info":{"name":"测试在线歌单","cover":null,"author":null,"description":null}})
        }
        "catalog/lyric" => {
            if body["cachedOnly"] == true {
                return Err(ErrorCode::NotFound);
            }
            json!({"lyric":"[offset:125]\n[00:01.234]原文歌词","tlyric":"[00:01.234]译文歌词","rlyric":"[00:01.234]roma","lxlyric":null})
        }
        "catalog/lyric/find" => {
            json!({"track":track("remote-1",true),"lyrics":{"lyric":"[00:01.234]歌词","tlyric":null,"rlyric":null,"lxlyric":null}})
        }
        "library/tracks" => json!({"ids":ids_for(data,user)}),
        "library/contains" => {
            let allowed: HashSet<_> = ids_for(data, user).into_iter().collect();
            json!({"ids":strings(body,"trackIds").into_iter().filter(|id| allowed.contains(id)).collect::<Vec<_>>()})
        }
        "library/search" => {
            json!({"items":data.tracks.values().filter(|track| data.stored.contains(&track.host_id()) && track.name.contains(text(body,"query"))).collect::<Vec<_>>()})
        }
        "playlists/list" => {
            json!({"items":data.playlists.values().filter(|playlist| playlist.owner_id == user || playlist.public).cloned().map(|mut playlist| { playlist.track_ids=None; playlist }).collect::<Vec<_>>()})
        }
        "playlists/get" => json!({"playlist":allowed(data,user,text(body,"id"),false)?}),
        "playlists/create" => {
            data.serial += 1;
            let id = format!("pl-new-{}", data.serial);
            let mut playlist =
                playlist(&id, user, body["public"] == true, strings(body, "trackIds"));
            playlist.name = text(body, "name").into();
            if !text(body, "coverId").is_empty() {
                let cover = data
                    .covers
                    .get(text(body, "coverId"))
                    .ok_or(ErrorCode::NotFound)?;
                if cover.0 != user {
                    return Err(ErrorCode::Forbidden);
                }
                playlist.cover_id = Some(text(body, "coverId").into());
            }
            data.playlists.insert(id, playlist.clone());
            json!({"playlist":playlist})
        }
        "playlists/update" => {
            let id = text(body, "id");
            let mut playlist = allowed(data, user, id, true)?;
            if let Some(name) = body["name"].as_str() {
                playlist.name = name.into();
            }
            if let Some(cover_id) = body["coverId"].as_str() {
                if !cover_id.is_empty()
                    && data
                        .covers
                        .get(cover_id)
                        .is_none_or(|cover| cover.0 != user)
                {
                    return Err(ErrorCode::Forbidden);
                }
                playlist.cover_id = (!cover_id.is_empty()).then(|| cover_id.into());
            }
            data.playlists.insert(id.into(), playlist.clone());
            json!({"playlist":playlist})
        }
        "playlists/tracks/add" | "playlists/tracks/remove" | "playlists/tracks/replace" => {
            let id = text(body, "id");
            let mut playlist = allowed(data, user, id, true)?;
            if body["expectedRevision"]
                .as_u64()
                .is_some_and(|revision| revision != playlist.revision)
            {
                return Err(ErrorCode::Conflict);
            }
            let requested = strings(body, "trackIds");
            let old = playlist.track_ids.clone().unwrap_or_default();
            let (ids, count) = if path.ends_with("/add") {
                let mut seen: HashSet<_> = old.iter().cloned().collect();
                let fresh: Vec<_> = requested
                    .into_iter()
                    .filter(|id| seen.insert(id.clone()))
                    .collect();
                let count = fresh.len();
                let ids = if body["at"] == "start" {
                    fresh.into_iter().chain(old).collect()
                } else {
                    old.into_iter().chain(fresh).collect()
                };
                (ids, count)
            } else if path.ends_with("/remove") {
                let remove: HashSet<_> = requested.into_iter().collect();
                let ids: Vec<_> = old
                    .iter()
                    .filter(|id| !remove.contains(*id))
                    .cloned()
                    .collect();
                let count = old.len() - ids.len();
                (ids, count)
            } else {
                let count = requested.len();
                (requested, count)
            };
            if ids.len() > PLAYLIST_TRACKS_MAX {
                return Err(ErrorCode::LimitExceeded);
            }
            if ids.iter().any(|id| !data.tracks.contains_key(id)) {
                return Err(ErrorCode::NotFound);
            }
            data.stored.extend(ids.iter().cloned());
            update_tracks(&mut playlist, ids);
            data.playlists.insert(id.into(), playlist.clone());
            if path.ends_with("/add") {
                json!({"added":count})
            } else if path.ends_with("/remove") {
                json!({"removed":count})
            } else {
                json!({"playlist":playlist})
            }
        }
        "playlists/delete" => {
            allowed(data, user, text(body, "id"), true)?;
            data.playlists.remove(text(body, "id"));
            json!({})
        }
        "playlists/cover/put" => {
            data.serial += 1;
            let id = format!("host-cover-{}", data.serial);
            let bytes = STANDARD
                .decode(text(body, "dataB64"))
                .map_err(|_| ErrorCode::BadRequest)?;
            data.covers
                .insert(id.clone(), (user, bytes, text(body, "contentType").into()));
            json!({"coverId":id})
        }
        "stars/set" => {
            let requested: Vec<StarItem> =
                serde_json::from_value(body["items"].clone()).map_err(|_| ErrorCode::BadRequest)?;
            for item in &requested {
                if let StarItem::Track { track_id } = item {
                    if !data.tracks.contains_key(track_id) {
                        return Err(ErrorCode::NotFound);
                    }
                    data.stored.insert(track_id.clone());
                }
            }
            let items = data.stars.entry(user).or_default();
            for item in requested {
                if body["starred"] == true {
                    if !items.contains(&item) {
                        items.push(item);
                    }
                } else {
                    items.retain(|before| before != &item);
                }
            }
            json!({})
        }
        "stars/list" => {
            json!({"items":data.stars.get(&user).cloned().unwrap_or_default().into_iter().map(|item| StarListItem { item, created_at:1700000000000 }).collect::<Vec<_>>()})
        }
        "ratings/set" => {
            data.ratings
                .entry(user)
                .or_default()
                .push(json!({"trackId":body["trackId"],"rating":body["rating"]}));
            json!({})
        }
        "ratings/list" => json!({"items":data.ratings.get(&user).cloned().unwrap_or_default()}),
        "queue/get" => json!({"queue":data.queues.get(&user)}),
        "queue/put" => {
            data.queues.insert(user, body["queue"].clone());
            json!({})
        }
        "playback/report" => {
            let report: PlaybackReportRequest =
                serde_json::from_value(body.clone()).map_err(|_| ErrorCode::BadRequest)?;
            if report.event == PlaybackEvent::Played
                && data.played.insert((
                    user,
                    report.track_id.clone(),
                    report.session_key.clone().unwrap_or_default(),
                ))
            {
                data.history
                    .entry(user)
                    .or_default()
                    .insert(0, report.track_id.clone());
                data.stored.insert(report.track_id.clone());
            }
            data.reports.push(report);
            json!({})
        }
        "playback/now-playing" => {
            json!({"items":data.reports.iter().filter(|report| report.event==PlaybackEvent::Started).map(|report| json!({"userName":"alice","trackId":report.track_id,"client":report.client,"updatedAt":1700000000000i64})).collect::<Vec<_>>()})
        }
        "history/recent" | "history/frequent" => {
            json!({"ids":data.history.get(&user).cloned().unwrap_or_default()})
        }
        "playback/prepare" => {
            data.serial += 1;
            let ticket = format!("audio-ticket-{}", data.serial);
            data.issued.push(ticket.clone());
            json!({"ticket":ticket,"track":data.tracks.get(text(body,"trackId")).ok_or(ErrorCode::NotFound)?,"media":data.media})
        }
        "cover/prepare" => {
            if let Some(id) = body["target"]["coverId"].as_str() {
                let cover = data.covers.get(id).ok_or(ErrorCode::NotFound)?;
                let public = data
                    .playlists
                    .values()
                    .any(|playlist| playlist.public && playlist.cover_id.as_deref() == Some(id));
                if cover.0 != user && !public {
                    return Err(ErrorCode::NotFound);
                }
            }
            data.serial += 1;
            json!({"ticket":format!("cover-ticket-{}",data.serial)})
        }
        "storage/get" => {
            json!({"items":strings(body,"keys").into_iter().filter_map(|key| data.storage.get(&key).map(|value| (key.clone(),value.clone()))).collect::<BTreeMap<_,_>>()})
        }
        "storage/put" => {
            let request: StoragePutRequest =
                serde_json::from_value(body.clone()).map_err(|_| ErrorCode::BadRequest)?;
            request.validate().map_err(|_| ErrorCode::BadRequest)?;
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
            for key in strings(body, "keys") {
                data.storage.remove(&key);
            }
            json!({})
        }
        "storage/list" => {
            let limit = body["limit"].as_u64().unwrap_or(256).clamp(1, 256) as usize;
            let items: Vec<_> = data
                .storage
                .iter()
                .filter(|(key, _)| {
                    key.starts_with(text(body, "prefix"))
                        && (text(body, "cursor").is_empty() || key.as_str() > text(body, "cursor"))
                })
                .take(limit + 1)
                .map(|(key, value)| json!({"key":key,"value":value}))
                .collect();
            let more = items.len() > limit;
            let cursor = if more {
                items[limit - 1]["key"].clone()
            } else {
                Value::Null
            };
            json!({"items":items.into_iter().take(limit).collect::<Vec<_>>(),"nextCursor":cursor})
        }
        _ => return Err(ErrorCode::Unsupported),
    })
}

pub struct Fixture {
    pub data: Arc<Mutex<Data>>,
    _directory: tempfile::TempDir,
    pub client: Client,
    pub host_client: Client,
    child: Child,
    server: JoinHandle<()>,
    counter: AtomicU64,
    plugin_socket: PathBuf,
    host_socket: PathBuf,
}

impl Fixture {
    pub async fn start() -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("fnmock-")
            .tempdir_in("/tmp")?;
        let host_socket = directory.path().join("host.sock");
        let plugin_socket = directory.path().join("plugin.sock");
        let data = Arc::new(Mutex::new(Data::default()));
        let router = Router::new().fallback(host).with_state(data.clone());
        let listener = UnixListener::bind(&host_socket)?;
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let child = spawn(&plugin_socket, &host_socket)?;
        let client = Client::builder()
            .unix_socket(plugin_socket.clone())
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()?;
        let host_client = Client::builder()
            .unix_socket(host_socket.clone())
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        let fixture = Self {
            data,
            _directory: directory,
            client,
            host_client,
            child,
            server,
            counter: AtomicU64::new(1),
            plugin_socket,
            host_socket,
        };
        fixture.ready().await?;
        Ok(fixture)
    }
    async fn ready(&self) -> Result<()> {
        timeout(Duration::from_secs(10), async {
            loop {
                if self
                    .client
                    .get("http://socket.invalid/v1/handshake")
                    .bearer_auth(TOKEN)
                    .send()
                    .await
                    .is_ok_and(|response| response.status() == StatusCode::OK)
                {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .context("飞牛插件握手未就绪")?;
        let response = self
            .client
            .post("http://socket.invalid/v1/configure")
            .bearer_auth(TOKEN)
            .json(&lxsc_proto::ConfigureRequest::default())
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::NO_CONTENT,
            "飞牛插件配置失败"
        );
        Ok(())
    }
    pub fn request(&self, method: Method, path: &str, token: &str, mount: &str) -> RequestBuilder {
        let request_id = format!("mock-req-{}", self.counter.fetch_add(1, Ordering::Relaxed));
        let mut request = self
            .client
            .request(method, format!("http://socket.invalid{path}"))
            .header(header::TOKEN, TOKEN)
            .header(header::REQUEST_ID, request_id)
            .header(header::MOUNT, mount)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CLIENT_IP, "127.0.0.1")
            .header(header::SECURE, "1");
        if !token.is_empty() {
            request = request.bearer_auth(token);
        }
        request
    }
    pub async fn login(&self, name: &str, digest: bool) -> Result<String> {
        let password = if digest {
            hex::encode(Sha256::digest(PASSWORD))
        } else {
            PASSWORD.into()
        };
        let value = success(
            self.request(
                Method::POST,
                "/music/api/v1/user/password-login",
                "",
                "/fnmusic",
            )
            .json(&json!({"username":name,"password":password,"deviceId":"test-device"})),
        )
        .await?;
        Ok(value["userToken"]
            .as_str()
            .context("登录缺少 userToken")?
            .into())
    }
    pub async fn restart(&mut self) -> Result<()> {
        self.client
            .post("http://socket.invalid/v1/shutdown")
            .bearer_auth(TOKEN)
            .send()
            .await?;
        timeout(Duration::from_secs(5), self.child.wait()).await??;
        if self.plugin_socket.exists() {
            std::fs::remove_file(&self.plugin_socket)?;
        }
        self.child = spawn(&self.plugin_socket, &self.host_socket)?;
        self.ready().await
    }
    pub async fn stop(&mut self) -> Result<()> {
        self.client
            .post("http://socket.invalid/v1/shutdown")
            .bearer_auth(TOKEN)
            .send()
            .await?;
        timeout(Duration::from_secs(5), self.child.wait()).await??;
        self.server.abort();
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = self.child.start_kill();
    }
}

fn spawn(socket: &Path, host: &Path) -> Result<Child> {
    Ok(Command::new(env!("CARGO_BIN_EXE_lxsc-plugin-fnmusic"))
        .env_clear()
        .env("LXSC_PLUGIN_ID", "fnmusic")
        .env("LXSC_PLUGIN_SOCKET", socket)
        .env("LXSC_HOST_SOCKET", host)
        .env("LXSC_PLUGIN_TOKEN", TOKEN)
        .env("LXSC_PROTOCOL", "1")
        .env("LXSC_LOG_LEVEL", "error")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?)
}

pub async fn success(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(status == StatusCode::OK, "飞牛请求失败 {status}：{text}");
    let value: Value = serde_json::from_str(&text)?;
    ensure!(
        value["code"] == 0 && value["msg"] == "ok",
        "飞牛响应壳错误：{text}"
    );
    Ok(value["data"].clone())
}

pub async fn failure(request: RequestBuilder, expected: StatusCode, binary: bool) -> Result<()> {
    let response = request.send().await?;
    ensure!(
        response.status() == expected,
        "状态应为 {expected}，实际 {}",
        response.status()
    );
    ensure!(
        response.headers()["cache-control"] == "no-store",
        "错误响应没有禁用缓存"
    );
    ensure!(
        !response.headers().contains_key(header::DELIVER)
            && !response.headers().contains_key(header::DELIVER_COVER),
        "失败请求不能交出票据"
    );
    let text = response.text().await?;
    if binary {
        ensure!(text.is_empty(), "下载错误不能输出正文");
    } else {
        let value: Value = serde_json::from_str(&text)?;
        ensure!(
            value["code"] == expected.as_u16() && value["data"].is_null(),
            "错误响应壳不正确"
        );
    }
    Ok(())
}
