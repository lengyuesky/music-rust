use std::collections::{HashMap, HashSet};

use axum::{http::StatusCode, response::Response};
use lxsc_proto::{AlbumRef, ArtistRef, Track, host::*};
use serde_json::{Value, json};

use crate::{
    common::{Call, FnError, FnResult, success},
    cover::cover_id,
    ids::{Resource, album_from_track, artist_from_track, track_resources},
};

// 宿主 catalog_tracks 单次最多接受一万个 ID，这里与 subsonic 插件一致取 2000。
const CATALOG_TRACKS_BATCH_SIZE: usize = 2_000;

pub struct TrackAccess {
    pub track: Track,
    pub id: String,
}

impl Call {
    pub async fn visible_tracks(&self) -> FnResult<Vec<Track>> {
        let ids = self
            .host
            .library_tracks(&UserIdRequest {
                user_id: self.user().id,
            })
            .await?
            .ids;
        self.tracks_for_ids(&ids).await
    }
    pub async fn tracks_for_ids(&self, ids: &[String]) -> FnResult<Vec<Track>> {
        let mut tracks = Vec::new();
        for ids in ids.chunks(CATALOG_TRACKS_BATCH_SIZE) {
            tracks.extend(
                self.host
                    .catalog_tracks(&CatalogTracksRequest { ids: ids.to_vec() })
                    .await?
                    .items,
            );
        }
        Ok(tracks)
    }
    pub async fn track_access(&self, guid: &str) -> FnResult<TrackAccess> {
        let Resource::Track { id } = self.resolve(guid, "track").await? else {
            unreachable!()
        };
        if let Some(grant) = self.app.granted(self.session_key(), guid)
            && grant.resource == (Resource::Track { id: id.clone() })
            && let Some(track) = grant.track
        {
            return Ok(TrackAccess { track, id });
        }
        let response = self
            .host
            .library_contains(&LibraryContainsRequest {
                user_id: self.user().id,
                track_ids: vec![id.clone()],
            })
            .await?;
        if !response.ids.contains(&id) {
            return Err(FnError::not_found());
        }
        let track = self
            .host
            .catalog_track(&CatalogTrackRequest {
                id: id.clone(),
                local_only: Some(true),
            })
            .await
            .map_err(|error| FnError::from(error).read())?
            .track;
        Ok(TrackAccess { track, id })
    }
    pub async fn playlist_access(&self, guid: &str, write: bool) -> FnResult<Playlist> {
        let Resource::Playlist { id } = self.resolve(guid, "playlist").await? else {
            unreachable!()
        };
        let playlist = self
            .host
            .playlists_get(&UserPlaylistRequest {
                user_id: self.user().id,
                id,
            })
            .await
            .map_err(|error| FnError::from(error).read())?
            .playlist;
        if write && playlist.owner_id != self.user().id && !self.user().is_admin {
            return Err(FnError::new(StatusCode::FORBIDDEN, "无权修改该歌单"));
        }
        Ok(playlist)
    }
}

pub async fn playlist_view(call: &Call, playlist: &Playlist) -> FnResult<Value> {
    let resource = Resource::Playlist {
        id: playlist.id.clone(),
    };
    let guid = resource.guid();
    let mut resources = vec![resource];
    let uploaded = playlist
        .cover_id
        .as_ref()
        .filter(|id| !id.is_empty())
        .map(|id| Resource::Cover { id: id.clone() });
    if let Some(cover) = &uploaded {
        resources.push(cover.clone());
    }
    call.register(resources).await?;
    let cover = if let Some(cover) = uploaded {
        cover.guid()
    } else {
        cover_id(
            "playlist",
            &guid,
            call.server_id().await?,
            &json!([playlist.id, playlist.revision, playlist.name]),
        )
    };
    Ok(
        json!({"guid":guid,"name":playlist.name,"coverId":cover,"trackCount":playlist.track_count,
        "createdAt":playlist.created_at/1000,"updatedAt":playlist.updated_at/1000,"revision":playlist.revision}),
    )
}

pub async fn playlists(call: &Call) -> FnResult<Response> {
    // Go 飞牛只有用户歌单，不把管理员可见榜单伪装成可写歌单。
    let playlists = call
        .host
        .playlists_list(&UserIdRequest {
            user_id: call.user().id,
        })
        .await?
        .items;
    let mut resources = Vec::new();
    for playlist in &playlists {
        resources.push(Resource::Playlist {
            id: playlist.id.clone(),
        });
        if let Some(id) = &playlist.cover_id {
            resources.push(Resource::Cover { id: id.clone() });
        }
    }
    call.register(resources).await?;
    let mut views = Vec::new();
    for playlist in &playlists {
        views.push(playlist_view(call, playlist).await?);
    }
    Ok(call.paged(
        views,
        true,
        &[
            "name",
            "trackCount",
            "createdAt",
            "updatedAt",
            "newTrackAddedAt",
        ],
    ))
}

pub async fn playlist_detail(call: &Call) -> FnResult<Response> {
    let playlist = call.playlist_access(call.query("guid"), false).await?;
    Ok(success(playlist_view(call, &playlist).await?))
}

pub async fn playlist_batch(call: &Call) -> FnResult<Response> {
    let guids: Vec<_> = call.query("guids").split(',').collect();
    if guids.len() > 100 {
        return Err(FnError::bad_request("歌单数量超限"));
    }
    let mut items = Vec::new();
    for guid in guids {
        let playlist = call.playlist_access(guid, false).await?;
        items.push(playlist_view(call, &playlist).await?);
    }
    Ok(success(json!({"total":items.len(),"list":items})))
}

pub async fn playlist_tracks(call: &Call) -> FnResult<Response> {
    let playlist = call
        .playlist_access(call.query("playlistGUID"), false)
        .await?;
    let tracks = call
        .tracks_for_ids(playlist.track_ids.as_deref().unwrap_or_default())
        .await?;
    render_tracks(call, tracks, true, false).await
}

pub async fn favorites(call: &Call) -> FnResult<Response> {
    let stars = call
        .host
        .stars_list(&StarsListRequest {
            user_id: call.user().id,
            kind: Some(StarKind::Track),
        })
        .await?
        .items;
    let ids: Vec<String> = stars
        .into_iter()
        .filter_map(|star| match star.item {
            StarItem::Track { track_id } => Some(track_id),
            _ => None,
        })
        .collect();
    render_tracks(call, call.tracks_for_ids(&ids).await?, false, false).await
}

pub async fn history(call: &Call) -> FnResult<Response> {
    let ids = call
        .host
        .history_recent(&HistoryRequest {
            user_id: call.user().id,
            limit: 200,
        })
        .await?
        .ids;
    render_tracks(call, call.tracks_for_ids(&ids).await?, false, false).await
}

pub async fn starred(call: &Call) -> FnResult<HashSet<String>> {
    Ok(call
        .host
        .stars_list(&StarsListRequest {
            user_id: call.user().id,
            kind: Some(StarKind::Track),
        })
        .await?
        .items
        .into_iter()
        .filter_map(|star| match star.item {
            StarItem::Track { track_id } => Some(track_id),
            _ => None,
        })
        .collect())
}

pub async fn render_tracks(
    call: &Call,
    mut tracks: Vec<Track>,
    whole: bool,
    transient: bool,
) -> FnResult<Response> {
    let requested = call.query("sort");
    let (field, direction) = requested.split_once(',').unwrap_or((requested, ""));
    let sort = if matches!(field, "name" | "title" | "duration")
        && matches!(direction, "" | "asc" | "desc")
    {
        tracks.sort_by(|a, b| {
            let order = if field == "duration" {
                a.duration_ms.cmp(&b.duration_ms)
            } else {
                a.name.cmp(&b.name)
            };
            if direction == "desc" {
                order.reverse()
            } else {
                order
            }
        });
        requested
    } else {
        ""
    };
    let total = tracks.len();
    let (start, end) = call.bounds(total, whole);
    let tracks = &tracks[start..end];
    call.register(tracks.iter().flat_map(track_resources).collect())
        .await?;
    let stars = starred(call).await?;
    let server_id = call.server_id().await?;
    let mut items = Vec::new();
    // cachedOnly 保证列表不会触发平台歌词请求；并发有界，不让 500 首列表串行探测。
    for chunk in tracks.chunks(16) {
        let known = futures_util::future::join_all(chunk.iter().map(|track| async {
            let id = track.id.clone().unwrap_or_else(|| track.host_id());
            call.host
                .catalog_lyric(&CatalogLyricRequest {
                    track_id: id,
                    cached_only: Some(true),
                })
                .await
                .is_ok_and(|lyrics| crate::lyrics::usable(&lyrics))
        }))
        .await;
        for (track, has_lyric) in chunk.iter().zip(known) {
            let id = track.id.clone().unwrap_or_else(|| track.host_id());
            if transient {
                grant_track(call, track);
            }
            items.push(track_view(
                track,
                &id,
                stars.contains(&id),
                has_lyric,
                server_id,
            ));
        }
    }
    Ok(success(json!({"list":items,"total":total,"sort":sort})))
}

pub fn grant_track(call: &Call, track: &Track) {
    for resource in track_resources(track) {
        let data = if matches!(resource, Resource::Track { .. }) {
            Some(track.clone())
        } else {
            None
        };
        call.app.grant(call.session_key(), resource, data);
    }
}

pub fn track_view(
    track: &Track,
    id: &str,
    favorite: bool,
    has_lyric: bool,
    server_id: &str,
) -> Value {
    let guid = Resource::Track { id: id.into() }.guid();
    let artists: Vec<_> = track.artists.iter().map(|artist| {
        let resource = Resource::Artist { artist: ArtistRef { platform: track.platform.clone(), id: artist.id.clone(),
            name: artist.name.clone(), avatar: None, album_count: None } };
        let artist_guid = resource.guid();
        json!({"guid":artist_guid,"name":artist.name,"coverId":cover_id("artist", &artist_guid, server_id, &resource)})
    }).collect();
    let album = Resource::Album {
        album: album_from_track(track),
    };
    let album_guid = album.guid();
    json!({"guid":guid,"title":track.name,"artists":artists,
        "album":{"guid":album_guid,"name":track.album.as_ref().map(|album| album.name.as_str()).unwrap_or_default(),
            "artists":artists,"coverId":cover_id("album", &album_guid, server_id, &album)},
        "genres":[],"duration":track.duration_ms,"audioSpec":{"duration":track.duration_ms,"path":format!("/online/{guid}")},
        "coverId":cover_id("track", &guid, server_id, track),"isFavorite":favorite,"isCue":false,
        "hasLyric":has_lyric,"accessStatus":0,"year":null,"trackNo":null,"discNo":null,"createdAt":0,"updatedAt":0})
}

pub async fn metadata(call: &Call, download: bool) -> FnResult<Response> {
    let guid = if download {
        call.query("trackGUID")
    } else {
        call.query("guid")
    };
    let access = call.track_access(guid).await?;
    let stars = starred(call).await?;
    // 只对当前曲目懒加载；超时或无歌词不妨碍元数据响应。
    let has_lyric = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        call.host.catalog_lyric(&CatalogLyricRequest {
            track_id: access.id.clone(),
            cached_only: None,
        }),
    )
    .await
    .is_ok_and(|result| result.is_ok_and(|lyrics| crate::lyrics::usable(&lyrics)));
    call.register(track_resources(&access.track)).await?;
    let mut view = track_view(
        &access.track,
        &access.id,
        stars.contains(&access.id),
        has_lyric,
        call.server_id().await?,
    );
    if download {
        crate::media::download_spec(call, guid, &mut view);
    }
    Ok(success(json!({"audioSpec":view["audioSpec"],"track":view})))
}

fn reference_id(id: &Option<String>) -> Option<&str> {
    id.as_deref().filter(|id| !id.is_empty() && *id != "0")
}

fn belongs(track: &Track, resource: &Resource) -> bool {
    match resource {
        Resource::Album { album } if track.platform == album.platform => {
            track.album.as_ref().is_some_and(|value| {
                if let Some(id) = reference_id(&album.id) {
                    reference_id(&value.id) == Some(id)
                } else {
                    value.name.trim() == album.name.trim()
                        && (album.artist.trim().is_empty()
                            || track
                                .artists
                                .iter()
                                .any(|artist| artist.name.trim() == album.artist.trim()))
                }
            })
        }
        Resource::Artist { artist } if track.platform == artist.platform => {
            track.artists.iter().any(|value| {
                if let Some(id) = reference_id(&artist.id) {
                    reference_id(&value.id) == Some(id)
                } else {
                    value.name.trim() == artist.name.trim()
                }
            })
        }
        _ => false,
    }
}

pub async fn tracks(call: &Call) -> FnResult<Response> {
    if !call.query("genreGUID").is_empty() {
        return render_tracks(call, vec![], false, false).await;
    }
    let album_guid = call.query("albumGUID");
    let artist_guid = call.query("artistGUID");
    let album = if album_guid.is_empty() {
        None
    } else {
        Some(call.resolve(album_guid, "album").await?)
    };
    let artist = if artist_guid.is_empty() {
        None
    } else {
        Some(call.resolve(artist_guid, "artist").await?)
    };
    let mut tracks = call.visible_tracks().await?;
    let mut online = false;
    if let Some(resource) = album.as_ref().or(artist.as_ref()) {
        let guid = if album.is_some() {
            album_guid
        } else {
            artist_guid
        };
        let has_local = tracks.iter().any(|track| belongs(track, resource));
        if call.app.granted(call.session_key(), guid).is_some() || !has_local {
            // 持久引用只用于公共平台目录；返回的子曲目仍只授权当前会话。
            tracks = match resource {
                Resource::Album { album } => {
                    call.host
                        .catalog_album(&AlbumRequest {
                            album: album.clone(),
                        })
                        .await?
                        .items
                }
                Resource::Artist { artist } => {
                    call.host
                        .catalog_artist_tracks(&CatalogArtistTracksRequest {
                            artist: artist.clone(),
                            limit: 50,
                        })
                        .await?
                        .items
                }
                _ => return Err(FnError::not_found()),
            };
            online = true;
        } else {
            tracks.retain(|track| belongs(track, resource));
        }
    }
    // 无原始 ID 引用可由平台补全 ID；不能用补全后的新 GUID 再过滤掉这些子曲目。
    if let Some(artist) = &artist {
        tracks.retain(|track| belongs(track, artist));
    }
    let mut seen = HashSet::new();
    tracks.retain(|track| seen.insert(track.host_id()));
    render_tracks(call, tracks, false, online).await
}

pub async fn group_view(call: &Call, resource: &Resource, count: u64) -> FnResult<Value> {
    let guid = resource.guid();
    let server_id = call.server_id().await?;
    match resource {
        Resource::Album { album } => {
            let artist = Resource::Artist {
                artist: ArtistRef {
                    platform: album.platform.clone(),
                    id: album.artist_id.clone(),
                    name: album.artist.clone(),
                    avatar: None,
                    album_count: None,
                },
            };
            call.register(vec![resource.clone(), artist.clone()])
                .await?;
            Ok(
                json!({"guid":guid,"name":album.name,"trackCount":count,"artists":[{"guid":artist.guid(),"name":album.artist}],
                "coverId":cover_id("album", &guid, server_id, album),"publishTime":album.publish_time}),
            )
        }
        Resource::Artist { artist } => {
            call.register(vec![resource.clone()]).await?;
            Ok(
                json!({"guid":guid,"name":artist.name,"trackCount":count,"albumCount":artist.album_count.unwrap_or_default(),
                "coverId":cover_id("artist", &guid, server_id, artist)}),
            )
        }
        _ => Err(FnError::not_found()),
    }
}

pub async fn groups(call: &Call, kind: &str) -> FnResult<Response> {
    let tracks = call.visible_tracks().await?;
    let filter = call.query("artistGUID");
    let artist = if kind == "album" && !filter.is_empty() {
        Some(call.resolve(filter, "artist").await?)
    } else {
        None
    };
    if let Some(resource) = &artist
        && (call.app.granted(call.session_key(), filter).is_some()
            || !tracks.iter().any(|track| belongs(track, resource)))
    {
        let Resource::Artist { artist } = resource else {
            unreachable!()
        };
        let response = call
            .host
            .catalog_artist_albums(&CatalogArtistAlbumsRequest {
                artist: artist.clone(),
                page: 1,
            })
            .await?;
        let mut items = Vec::new();
        for album in response.items {
            let count = album.track_count.unwrap_or_default();
            let resource = Resource::Album { album };
            call.app.grant(call.session_key(), resource.clone(), None);
            items.push(group_view(call, &resource, count).await?);
        }
        return Ok(call.paged(items, false, &["name", "trackCount"]));
    }
    let mut groups: Vec<(Resource, u64)> = Vec::new();
    let mut seen = HashMap::new();
    for track in tracks {
        if artist
            .as_ref()
            .is_some_and(|artist| !belongs(&track, artist))
        {
            continue;
        }
        let resources = if kind == "album" {
            vec![Resource::Album {
                album: album_from_track(&track),
            }]
        } else {
            track_resources(&track)
                .into_iter()
                .filter(|resource| resource.kind() == "artist")
                .collect()
        };
        for resource in resources {
            let guid = resource.guid();
            if let Some(index) = seen.get(&guid).copied() {
                let group: &mut (Resource, u64) = &mut groups[index];
                group.1 += 1;
            } else {
                seen.insert(guid, groups.len());
                groups.push((resource, 1));
            }
        }
    }
    call.register(
        groups
            .iter()
            .map(|(resource, _)| resource.clone())
            .collect(),
    )
    .await?;
    let mut items = Vec::new();
    for (resource, count) in groups {
        items.push(group_view(call, &resource, count).await?);
    }
    Ok(call.paged(items, false, &["name", "trackCount"]))
}

pub async fn group_detail(call: &Call, kind: &str) -> FnResult<Response> {
    let guid = call.query("guid");
    let resource = call.resolve(guid, kind).await?;
    let tracks = call.visible_tracks().await?;
    let count = tracks
        .iter()
        .filter(|track| belongs(track, &resource))
        .count() as u64;
    if count > 0 && call.app.granted(call.session_key(), guid).is_none() {
        return Ok(success(group_view(call, &resource, count).await?));
    }
    let mut view = match resource {
        Resource::Album { album } => {
            let response = call.host.catalog_album(&AlbumRequest { album }).await?;
            let count = response.items.len() as u64;
            group_view(
                call,
                &Resource::Album {
                    album: response.album,
                },
                count,
            )
            .await?
        }
        Resource::Artist { artist } => {
            let response = call.host.catalog_artist(&ArtistRequest { artist }).await?;
            let mut view = group_view(
                call,
                &Resource::Artist {
                    artist: response.artist,
                },
                response.track_count.unwrap_or_default(),
            )
            .await?;
            view["description"] = json!(response.description);
            view
        }
        _ => return Err(FnError::not_found()),
    };
    // 平台补全无 ID 引用时也保持客户端已经持有的入口 GUID。
    view["guid"] = json!(guid);
    Ok(success(view))
}

pub fn group_from_track(track: &Track, kind: &str) -> Resource {
    if kind == "album" {
        Resource::Album {
            album: album_from_track(track),
        }
    } else {
        Resource::Artist {
            artist: artist_from_track(track),
        }
    }
}

pub fn album_artist(album: &AlbumRef) -> Resource {
    Resource::Artist {
        artist: ArtistRef {
            platform: album.platform.clone(),
            id: album.artist_id.clone(),
            name: album.artist.clone(),
            avatar: None,
            album_count: None,
        },
    }
}
