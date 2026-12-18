use std::collections::{HashMap, HashSet};

use lxsc_proto::{Track, TrackAlbum, TrackArtist, host::*};
use serde_json::{Value, json};

use crate::{
    RequestContext,
    ids::{Reference, remote_id, track_id},
    objects::{GENERATED_TIME, board_object, now_ms, platform_name, playlist_object, timestamp},
    response::{ApiError, ApiResult, Payload},
};

pub(crate) async fn handle(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    match endpoint {
        "getPlaylists" => playlists(ctx).await,
        "getPlaylist" => playlist(ctx).await,
        "createPlaylist" => create_playlist(ctx).await,
        "updatePlaylist" => update_playlist(ctx).await,
        "deletePlaylist" => {
            let id = ctx.params.require("id")?;
            writable(&id)?;
            ctx.host
                .playlists_delete(&UserPlaylistRequest {
                    user_id: ctx.user.id,
                    id,
                })
                .await?;
            Ok(Payload::empty())
        }
        "star" | "unstar" => set_stars(ctx, endpoint == "star").await,
        "getStarred" | "getStarred2" => starred(ctx, endpoint).await,
        "setRating" => {
            let id = ctx.params.require("id")?;
            track_id(&id)?;
            let rating = ctx
                .params
                .require("rating")?
                .parse::<u8>()
                .ok()
                .filter(|rating| *rating <= 5)
                .ok_or_else(|| ApiError::invalid("评分必须是 0–5 的整数"))?;
            ctx.host
                .catalog_track(&CatalogTrackRequest {
                    id: id.clone(),
                    local_only: None,
                })
                .await?;
            ctx.host
                .ratings_set(&RatingsSetRequest {
                    user_id: ctx.user.id,
                    track_id: id,
                    rating,
                })
                .await?;
            Ok(Payload::empty())
        }
        "getPlayQueue" => play_queue(ctx).await,
        "savePlayQueue" => save_queue(ctx).await,
        "scrobble" => scrobble(ctx).await,
        "getNowPlaying" => now_playing(ctx).await,
        _ => Err(ApiError::new(0, "不支持此资料库方法")),
    }
}

fn writable(id: &str) -> ApiResult<()> {
    if id.starts_with("lb-") || id.starts_with("sl-") {
        Err(ApiError::new(50, "在线榜单和在线歌单为只读歌单"))
    } else {
        Ok(())
    }
}

async fn playlists(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let username = ctx.params.get("username");
    let user_id = if username.is_empty() || username == ctx.user.name {
        ctx.user.id
    } else {
        if !ctx.user.is_admin {
            return Err(ApiError::forbidden());
        }
        ctx.host
            .users_list(&Empty {})
            .await?
            .items
            .into_iter()
            .find(|user| user.name == username)
            .ok_or_else(ApiError::not_found)?
            .id
    };
    let playlists = ctx
        .host
        .playlists_list(&UserIdRequest { user_id })
        .await?
        .items;
    let mut objects = playlists
        .iter()
        .map(|playlist| playlist_object(playlist, None))
        .collect::<Vec<_>>();
    let boards = ctx
        .host
        .catalog_boards(&CatalogBoardsRequest { platform: None })
        .await?
        .items;
    objects.extend(boards.iter().map(|board| board_object(board, None)));
    Ok(Payload::new("playlists", json!({"playlist": objects})))
}

async fn playlist(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let id = ctx.params.require("id")?;
    if id.starts_with("lb-") {
        remote_id(&id, "lb-")?;
        let response = ctx.host.catalog_board(&CatalogBoardRequest { id }).await?;
        let mut object = board_object(&response.board, Some(&response.items));
        object["entry"] = json!(ctx.songs(&response.items, None));
        return Ok(Payload::new("playlist", object));
    }
    if id.starts_with("sl-") {
        return online_playlist(ctx, &id).await;
    }
    let playlist = ctx
        .host
        .playlists_get(&UserPlaylistRequest {
            user_id: ctx.user.id,
            id,
        })
        .await?
        .playlist;
    full_playlist(ctx, &playlist).await
}

async fn full_playlist(ctx: &mut RequestContext, playlist: &Playlist) -> ApiResult<Payload> {
    let tracks = ctx
        .tracks(playlist.track_ids.clone().unwrap_or_default())
        .await?;
    let mut object = playlist_object(playlist, Some(&tracks));
    object["entry"] = json!(ctx.songs(&tracks, None));
    Ok(Payload::new("playlist", object))
}

async fn online_playlist(ctx: &mut RequestContext, id: &str) -> ApiResult<Payload> {
    let (platform, key) = remote_id(id, "sl-")?;
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    let mut info = None;
    for page in 1..=100 {
        let response = ctx
            .host
            .catalog_songlist(&CatalogSonglistRequest {
                platform: platform.into(),
                id: key.into(),
                page,
            })
            .await?;
        info.get_or_insert(response.info);
        let before = tracks.len();
        for track in response.page.items {
            if seen.insert(track.host_id()) && tracks.len() < PLAYLIST_TRACKS_MAX {
                tracks.push(track);
            }
        }
        if !response.page.has_more || tracks.len() == before || tracks.len() >= PLAYLIST_TRACKS_MAX
        {
            break;
        }
    }
    let info = info.ok_or_else(ApiError::not_found)?;
    Ok(Payload::new(
        "playlist",
        json!({
            "id": id, "name": info.name, "comment": info.description.unwrap_or_default(), "owner": info.author.unwrap_or_else(|| platform_name(platform).into()),
            "public": true, "songCount": tracks.len(), "duration": tracks.iter().fold(0u64, |duration, track| duration.saturating_add(track.duration_ms / 1000)),
            "created": GENERATED_TIME, "changed": GENERATED_TIME, "coverArt": id, "entry": ctx.songs(&tracks, None),
        }),
    ))
}

async fn ensure_tracks(ctx: &RequestContext, ids: Vec<String>) -> ApiResult<Vec<String>> {
    if ids.len() > PLAYLIST_TRACKS_MAX {
        return Err(ApiError::new(0, "歌单最多容纳 2000 首曲目"));
    }
    for id in &ids {
        track_id(id)?;
    }
    let mut known = ctx
        .tracks(ids.clone())
        .await?
        .into_iter()
        .map(|track| track.host_id())
        .collect::<HashSet<_>>();
    let mut result = Vec::new();
    for id in ids {
        if !known.contains(&id) {
            match ctx.track(&id, None).await {
                Ok(_) => {
                    known.insert(id.clone());
                }
                Err(error) if error.code == 70 => continue,
                Err(error) => return Err(error),
            }
        }
        result.push(id);
    }
    Ok(result)
}

async fn create_playlist(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let id = ctx.params.get("playlistId").to_owned();
    writable(&id)?;
    let name = if id.is_empty() {
        Some(ctx.params.require("name")?)
    } else {
        ctx.params.optional("name").filter(|name| !name.is_empty())
    };
    let tracks = ensure_tracks(ctx, ctx.params.all("songId")).await?;
    let playlist = if id.is_empty() {
        ctx.host
            .playlists_create(&PlaylistsCreateRequest {
                user_id: ctx.user.id,
                name: name.expect("新建歌单已检查名称"),
                comment: ctx.params.optional("comment"),
                public: ctx.params.boolean("public")?,
                track_ids: Some(tracks),
                cover_id: None,
            })
            .await?
            .playlist
    } else {
        let before = ctx
            .host
            .playlists_get(&UserPlaylistRequest {
                user_id: ctx.user.id,
                id: id.clone(),
            })
            .await?
            .playlist;
        let replaced = ctx
            .host
            .playlists_tracks_replace(&PlaylistsTracksReplaceRequest {
                user_id: ctx.user.id,
                id: id.clone(),
                track_ids: tracks,
                expected_revision: Some(before.revision),
            })
            .await?
            .playlist;
        if let Some(name) = name {
            ctx.host
                .playlists_update(&PlaylistsUpdateRequest {
                    user_id: ctx.user.id,
                    id,
                    name: Some(name),
                    comment: None,
                    public: None,
                    cover_id: None,
                })
                .await?
                .playlist
        } else {
            replaced
        }
    };
    // 返回读取结果，不能把宿主写失败伪装成成功或盲信缺失 trackIds 的摘要。
    let playlist = ctx
        .host
        .playlists_get(&UserPlaylistRequest {
            user_id: ctx.user.id,
            id: playlist.id.clone(),
        })
        .await?
        .playlist;
    full_playlist(ctx, &playlist).await
}

async fn update_playlist(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let id = ctx.params.require("playlistId")?;
    writable(&id)?;
    let before = ctx
        .host
        .playlists_get(&UserPlaylistRequest {
            user_id: ctx.user.id,
            id: id.clone(),
        })
        .await?
        .playlist;
    if before.owner_id != ctx.user.id && !ctx.user.is_admin {
        return Err(ApiError::forbidden());
    }
    let removed = ctx
        .params
        .all("songIndexToRemove")
        .into_iter()
        .map(|index| {
            index
                .parse::<usize>()
                .map_err(|_| ApiError::invalid("移除曲目的索引必须是非负整数"))
        })
        .collect::<ApiResult<HashSet<_>>>()?;
    let added = ensure_tracks(ctx, ctx.params.all("songIdToAdd")).await?;
    let old = before.track_ids.unwrap_or_default();
    if removed.iter().any(|index| *index >= old.len()) {
        return Err(ApiError::invalid("移除曲目的索引超出歌单范围"));
    }
    let comment = ctx.params.optional("comment");
    let public = ctx.params.boolean("public")?;
    let name = ctx.params.optional("name").filter(|name| !name.is_empty());
    if !removed.is_empty() || !added.is_empty() {
        // Go 版把新增歌曲放在前端；按旧列表索引删除，并用版本防止并发覆盖。
        let tracks = added
            .into_iter()
            .chain(
                old.into_iter()
                    .enumerate()
                    .filter_map(|(index, id)| (!removed.contains(&index)).then_some(id)),
            )
            .collect::<Vec<_>>();
        if tracks.len() > PLAYLIST_TRACKS_MAX {
            return Err(ApiError::new(0, "歌单最多容纳 2000 首曲目"));
        }
        ctx.host
            .playlists_tracks_replace(&PlaylistsTracksReplaceRequest {
                user_id: ctx.user.id,
                id: id.clone(),
                track_ids: tracks,
                expected_revision: Some(before.revision),
            })
            .await?;
    }
    if name.is_some() || comment.is_some() || public.is_some() {
        ctx.host
            .playlists_update(&PlaylistsUpdateRequest {
                user_id: ctx.user.id,
                id,
                name,
                comment,
                public,
                cover_id: None,
            })
            .await?;
    }
    Ok(Payload::empty())
}

async fn set_stars(ctx: &mut RequestContext, starred: bool) -> ApiResult<Payload> {
    let ids = ctx
        .params
        .all("id")
        .into_iter()
        .chain(ctx.params.all("albumId"))
        .chain(ctx.params.all("artistId"))
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Err(ApiError::missing("id、albumId 或 artistId"));
    }
    if ids.len() > PLAYLIST_TRACKS_MAX {
        return Err(ApiError::new(0, "一次最多修改 2000 项收藏"));
    }
    let mut items = Vec::new();
    for id in ids {
        let item = if id.starts_with("ar-") || id.starts_with("al-") {
            match ctx.ids.resolve(&ctx.host, &id).await? {
                Reference::Artist { artist } => StarItem::Artist { artist },
                Reference::Album { album } => StarItem::Album { album },
            }
        } else {
            track_id(&id)?;
            if starred {
                ctx.track(&id, None).await?;
            }
            StarItem::Track { track_id: id }
        };
        items.push(item);
    }
    ctx.host
        .stars_set(&StarsSetRequest {
            user_id: ctx.user.id,
            starred,
            items,
        })
        .await?;
    Ok(Payload::empty())
}

async fn starred(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    let entries = ctx.stars().await?;
    let mut track_ids = Vec::new();
    let mut albums = Vec::new();
    let mut artists = Vec::new();
    for entry in entries {
        match entry.item {
            StarItem::Track { track_id } => track_ids.push(track_id),
            StarItem::Artist { artist } => {
                let mut object = ctx.artist_object(&artist);
                object["starred"] = json!(timestamp(entry.created_at));
                artists.push(object);
            }
            StarItem::Album { album } => {
                let mut object = ctx.album_object(&album, None);
                object["starred"] = json!(timestamp(entry.created_at));
                albums.push(object);
            }
        }
    }
    let tracks = ctx.tracks(track_ids).await?;
    Ok(Payload::new(
        if endpoint == "getStarred" {
            "starred"
        } else {
            "starred2"
        },
        json!({"song": ctx.songs(&tracks, None), "album": albums, "artist": artists}),
    ))
}

async fn save_queue(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let ids = ctx.params.all("id");
    if ids.len() > PLAYLIST_TRACKS_MAX {
        return Err(ApiError::new(0, "播放队列最多容纳 2000 首曲目"));
    }
    for id in &ids {
        track_id(id)?;
    }
    let current = ctx.params.optional("current").filter(|id| !id.is_empty());
    if current
        .as_ref()
        .is_some_and(|current| !ids.contains(current))
    {
        return Err(ApiError::invalid("当前曲目不在播放队列中"));
    }
    let position = match ctx.params.get("position") {
        "" => 0,
        value => value
            .parse::<u64>()
            .map_err(|_| ApiError::invalid("播放位置必须是非负毫秒数"))?,
    };
    ctx.host
        .queue_put(&QueuePutRequest {
            user_id: ctx.user.id,
            queue: Queue {
                track_ids: ids,
                current_id: current,
                position_ms: position,
                changed_at: now_ms(),
                changed_by: ctx.client()?,
            },
        })
        .await?;
    Ok(Payload::empty())
}

fn unavailable_track(id: &str) -> Track {
    let (platform, key) = id
        .strip_prefix("tr-")
        .and_then(|id| id.split_once('-'))
        .unwrap_or(("wy", "missing"));
    Track {
        id: Some(id.into()),
        platform: platform.into(),
        key: key.into(),
        name: "无法读取的歌曲".into(),
        artists: vec![TrackArtist {
            name: "未知歌手".into(),
            id: None,
        }],
        album: Some(TrackAlbum {
            name: "未知专辑".into(),
            id: None,
        }),
        duration_ms: 0,
        cover: None,
        qualities: Vec::new(),
        extra: None,
    }
}

async fn play_queue(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let Some(queue) = ctx.host.queue_get(&ctx.user_id()).await?.queue else {
        return Ok(Payload::empty());
    };
    let tracks = ctx
        .tracks(queue.track_ids.clone())
        .await?
        .into_iter()
        .map(|track| (track.host_id(), track))
        .collect::<HashMap<_, _>>();
    let entries = queue
        .track_ids
        .iter()
        .map(|id| {
            ctx.song_object(
                &tracks
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| unavailable_track(id)),
                None,
            )
        })
        .collect::<Vec<_>>();
    let mut object = json!({"entry": entries, "position": queue.position_ms, "username": ctx.user.name, "changed": timestamp(queue.changed_at), "changedBy": queue.changed_by});
    if let Some(current) = queue.current_id {
        object["current"] = json!(current);
    }
    Ok(Payload::new("playQueue", object))
}

async fn scrobble(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let ids = ctx.params.all("id");
    if ids.is_empty() {
        return Err(ApiError::missing("id"));
    }
    if ids.len() > PLAYLIST_TRACKS_MAX {
        return Err(ApiError::new(0, "一次最多上报 2000 首曲目"));
    }
    for id in &ids {
        track_id(id)?;
    }
    let times = ctx.params.all("time");
    if !times.is_empty() && times.len() != ids.len() {
        return Err(ApiError::invalid("time 数组必须与 id 数组一一对应"));
    }
    let times = times
        .iter()
        .map(|time| {
            time.parse::<i64>()
                .ok()
                .filter(|time| *time > 0)
                .ok_or_else(|| ApiError::invalid("上报时间必须是正的 Unix 毫秒时间戳"))
        })
        .collect::<ApiResult<Vec<_>>>()?;
    let event = if ctx.params.boolean("submission")? == Some(false) {
        PlaybackEvent::Started
    } else {
        PlaybackEvent::Played
    };
    let client = ctx.client()?;
    let session = ctx
        .params
        .optional("session")
        .filter(|session| !session.is_empty());
    if session.as_ref().is_some_and(|session| session.len() > 128) {
        return Err(ApiError::invalid("会话标识不能超过 128 字节"));
    }
    for (index, id) in ids.into_iter().enumerate() {
        let duration_ms = if event == PlaybackEvent::Played {
            Some(ctx.track(&id, None).await?.duration_ms)
        } else {
            None
        };
        ctx.host
            .playback_report(&PlaybackReportRequest {
                user_id: ctx.user.id,
                track_id: id,
                event,
                client: client.clone(),
                session_key: session.clone(),
                played_at: times.get(index).copied(),
                duration_ms,
            })
            .await?;
    }
    Ok(Payload::empty())
}

async fn now_playing(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let entries = ctx.host.playback_now_playing(&Empty {}).await?.items;
    let tracks = ctx
        .tracks(entries.iter().map(|entry| entry.track_id.clone()).collect())
        .await?
        .into_iter()
        .map(|track| (track.host_id(), track))
        .collect::<HashMap<_, _>>();
    let mut output = Vec::<Value>::new();
    for entry in entries {
        let Some(track) = tracks.get(&entry.track_id) else {
            continue;
        };
        let mut object = ctx.song_object(track, None);
        object["username"] = json!(entry.user_name);
        object["minutesAgo"] = json!(now_ms().saturating_sub(entry.updated_at).max(0) / 60_000);
        object["playerName"] = json!(entry.client);
        object["playerId"] = json!(0);
        output.push(object);
    }
    Ok(Payload::new("nowPlaying", json!({"entry": output})))
}
