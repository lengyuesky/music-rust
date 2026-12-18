use std::collections::{BTreeMap, HashSet};

use lxsc_proto::{ArtistRef, Track, host::*};
use rand::seq::SliceRandom as _;
use serde_json::{Value, json};

use crate::{
    RequestContext,
    ids::{Reference, album_id, artist_id, artist_page, parse_artist_page, remote_id},
    objects::{
        AlbumGroup, GENERATED_TIME, album_artist, album_year, group_albums, group_artists,
        platform_name, track_album, track_artists,
    },
    params::page,
    response::{ApiError, ApiResult, Payload},
};

pub(crate) async fn handle(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    match endpoint {
        "search" | "search2" | "search3" => crate::search::handle(ctx, endpoint).await,
        "getIndexes" | "getArtists" => indexes(ctx, endpoint).await,
        "getMusicDirectory" => directory(ctx).await,
        "getGenres" => genres(ctx).await,
        "getArtist" => artist(ctx).await,
        "getArtistInfo" | "getArtistInfo2" => artist_info(ctx, endpoint).await,
        "getAlbum" => album(ctx).await,
        "getAlbumInfo" | "getAlbumInfo2" => album_info(ctx).await,
        "getSong" => {
            let id = ctx.params.require("id")?;
            let track = ctx.track(&id, None).await?;
            Ok(Payload::new("song", ctx.song_object(&track, None)))
        }
        "getTopSongs" | "getSimilarSongs" | "getSimilarSongs2" => {
            related_tracks(ctx, endpoint).await
        }
        "getAlbumList" | "getAlbumList2" => album_list(ctx, endpoint).await,
        "getRandomSongs" | "getSongsByGenre" => song_list(ctx, endpoint).await,
        "getSongLists" => online_songlists(ctx).await,
        _ => Err(ApiError::new(0, "不支持此曲库方法")),
    }
}

async fn indexes(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    let tracks = ctx.library().await?;
    let mut artists = group_artists(&tracks);
    let mut seen = artists.iter().map(artist_id).collect::<HashSet<_>>();
    for entry in ctx.stars().await? {
        if let StarItem::Artist { artist } = entry.item
            && seen.insert(artist_id(&artist))
        {
            artists.push(artist);
        }
    }
    artists.sort_by(|a, b| a.name.cmp(&b.name));
    let mut index: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for artist in artists {
        let letter = artist
            .name
            .trim()
            .chars()
            .next()
            .filter(char::is_ascii_alphabetic)
            .map_or_else(
                || "#".into(),
                |letter| letter.to_ascii_uppercase().to_string(),
            );
        index
            .entry(letter)
            .or_default()
            .push(ctx.artist_object(&artist));
    }
    let index = index
        .into_iter()
        .map(|(name, artist)| json!({"name": name, "artist": artist}))
        .collect::<Vec<_>>();
    Ok(Payload::new(
        if endpoint == "getArtists" {
            "artists"
        } else {
            "indexes"
        },
        json!({"index": index, "lastModified": 0, "ignoredArticles": ""}),
    ))
}

async fn genres(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let tracks = ctx.library().await?;
    let settings = ctx.settings().await?;
    let genres = settings.platforms.iter().map(|platform| {
        let matching = tracks.iter().filter(|track| track.platform == platform.id).collect::<Vec<_>>();
        let albums = matching.iter().map(|track| album_id(&track_album(track))).collect::<HashSet<_>>();
        json!({"value": platform_name(&platform.id), "songCount": matching.len(), "albumCount": albums.len()})
    }).collect::<Vec<_>>();
    Ok(Payload::new("genres", json!({"genre": genres})))
}

async fn artist(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let id = ctx.params.require("id")?;
    let reference = ctx.ids.resolve_artist(&ctx.host, &id).await?;
    let detail = ctx
        .host
        .catalog_artist(&ArtistRequest {
            artist: reference.clone(),
        })
        .await?;
    let albums = ctx
        .host
        .catalog_artist_albums(&CatalogArtistAlbumsRequest {
            artist: reference,
            page: 1,
        })
        .await?
        .items;
    let mut object = ctx.artist_object(&detail.artist);
    object["id"] = json!(id);
    object["albumCount"] = json!(albums.len());
    object["album"] = json!(
        albums
            .iter()
            .map(|album| ctx.album_object(album, None))
            .collect::<Vec<_>>()
    );
    Ok(Payload::new("artist", object))
}

async fn artist_info(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    let id = ctx.params.require("id")?;
    let reference = ctx.ids.resolve_artist(&ctx.host, &id).await?;
    let detail = ctx
        .host
        .catalog_artist(&ArtistRequest {
            artist: reference.clone(),
        })
        .await?;
    let count = ctx.params.count("count", 20);
    let tracks = ctx
        .host
        .catalog_artist_tracks(&CatalogArtistTracksRequest {
            artist: reference.clone(),
            limit: 200,
        })
        .await?
        .items;
    let mut similar = Vec::new();
    let mut seen = HashSet::new();
    for artist in tracks.iter().flat_map(track_artists) {
        if artist.name != reference.name && seen.insert(artist_id(&artist)) && similar.len() < count
        {
            similar.push(ctx.artist_object(&artist));
        }
    }
    let image = ctx.cover_url(&id);
    Ok(Payload::new(
        if endpoint == "getArtistInfo" {
            "artistInfo"
        } else {
            "artistInfo2"
        },
        json!({
            "biography": detail.description.unwrap_or_default(), "musicBrainzId": "", "lastFmUrl": "",
            "smallImageUrl": image, "mediumImageUrl": image, "largeImageUrl": image, "similarArtist": similar,
        }),
    ))
}

async fn album(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let id = ctx.params.require("id")?;
    let reference = if id.starts_with("tr-") {
        track_album(&ctx.track(&id, None).await?)
    } else {
        ctx.ids.resolve_album(&ctx.host, &id).await?
    };
    let response = ctx
        .host
        .catalog_album(&AlbumRequest { album: reference })
        .await?;
    let mut object = ctx.album_object(&response.album, Some(&response.items));
    let album_id = object["id"]
        .as_str()
        .expect("专辑对象有字符串 ID")
        .to_owned();
    object["song"] = json!(ctx.songs(&response.items, Some(&album_id)));
    Ok(Payload::new("album", object))
}

async fn album_info(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let id = ctx.params.require("id")?;
    let reference = if id.starts_with("tr-") {
        track_album(&ctx.track(&id, None).await?)
    } else {
        ctx.ids.resolve_album(&ctx.host, &id).await?
    };
    let id = ctx.ids.album(&reference);
    let image = ctx.cover_url(&id);
    // 协议 8.3 没有专辑简介或 Last.fm 资料，不伪造上游内容。
    Ok(Payload::new(
        "albumInfo",
        json!({"notes": "", "musicBrainzId": "", "lastFmUrl": "", "smallImageUrl": image, "mediumImageUrl": image, "largeImageUrl": image}),
    ))
}

async fn related_tracks(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    let count = ctx.params.count("count", 50);
    let mut exclude = None;
    let reference = if endpoint == "getTopSongs" {
        let name = ctx.params.require("artist")?;
        let library = ctx.library().await?;
        match group_artists(&library)
            .into_iter()
            .find(|artist| artist.name == name)
        {
            Some(artist) => artist,
            None => {
                let settings = ctx.settings().await?;
                let Some(platform) = settings.platforms.first() else {
                    return Ok(Payload::new("topSongs", json!({"song": []})));
                };
                ArtistRef {
                    platform: platform.id.clone(),
                    id: None,
                    name,
                    avatar: None,
                    album_count: None,
                }
            }
        }
    } else {
        let id = ctx.params.require("id")?;
        if id.starts_with("ar-") {
            ctx.ids.resolve_artist(&ctx.host, &id).await?
        } else {
            let track = ctx.track(&id, Some(true)).await?;
            exclude = Some(id);
            track_artists(&track).remove(0)
        }
    };
    let tracks = ctx
        .host
        .catalog_artist_tracks(&CatalogArtistTracksRequest {
            artist: reference,
            limit: 500,
        })
        .await?
        .items;
    let tracks = tracks
        .into_iter()
        .filter(|track| exclude.as_ref().is_none_or(|id| track.host_id() != *id))
        .take(count)
        .collect::<Vec<_>>();
    let name = match endpoint {
        "getTopSongs" => "topSongs",
        "getSimilarSongs" => "similarSongs",
        _ => "similarSongs2",
    };
    Ok(Payload::new(
        name,
        json!({"song": ctx.songs(&tracks, None)}),
    ))
}

async fn album_list(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    let kind = ctx.params.require("type")?;
    let years = if kind == "byYear" {
        let year = |key| {
            ctx.params
                .require(key)?
                .parse::<i32>()
                .ok()
                .filter(|year| (1..=9999).contains(year))
                .ok_or_else(|| ApiError::invalid(format!("参数 {key} 必须是 1–9999 的年份")))
        };
        Some((year("fromYear")?, year("toYear")?))
    } else {
        None
    };
    let size = ctx.params.count("size", 10);
    let offset = ctx.params.offset("offset");
    let tracks = match kind.as_str() {
        "recent" | "frequent" => {
            let request = HistoryRequest {
                user_id: ctx.user.id,
                limit: 500,
            };
            let ids = if kind == "recent" {
                ctx.host.history_recent(&request).await?.ids
            } else {
                ctx.host.history_frequent(&request).await?.ids
            };
            ctx.tracks(ids).await?
        }
        "starred" => {
            let ids = ctx
                .stars()
                .await?
                .into_iter()
                .filter_map(|entry| match entry.item {
                    StarItem::Track { track_id } => Some(track_id),
                    _ => None,
                })
                .collect();
            ctx.tracks(ids).await?
        }
        _ => ctx.library().await?,
    };
    let tracks = tracks
        .into_iter()
        .filter(|track| kind != "byGenre" || matches_genre(track, ctx.params.get("genre")))
        .collect::<Vec<_>>();
    let mut groups = group_albums(&tracks);
    if kind == "starred" {
        let mut seen = groups
            .iter()
            .map(|group| album_id(&group.album))
            .collect::<HashSet<_>>();
        for entry in ctx.stars().await? {
            if let StarItem::Album { album } = entry.item
                && seen.insert(album_id(&album))
            {
                groups.push(AlbumGroup {
                    album,
                    tracks: Vec::new(),
                });
            }
        }
    }
    ctx.ids
        .restore_albums(
            &ctx.host,
            groups.iter_mut().map(|group| &mut group.album).collect(),
        )
        .await?;
    match kind.as_str() {
        "alphabeticalByName" => groups.sort_by(|a, b| a.album.name.cmp(&b.album.name)),
        "alphabeticalByArtist" => groups.sort_by(|a, b| {
            a.album
                .artist
                .cmp(&b.album.artist)
                .then_with(|| a.album.name.cmp(&b.album.name))
        }),
        "highest" => groups.sort_by_key(|group| {
            std::cmp::Reverse(
                group
                    .tracks
                    .iter()
                    .map(|track| u64::from(*ctx.ratings.get(&track.host_id()).unwrap_or(&0)))
                    .sum::<u64>()
                    * 1000
                    / (group.tracks.len().max(1) as u64),
            )
        }),
        "random" => groups.shuffle(&mut rand::thread_rng()),
        "newest" => {
            groups.sort_by_key(|group| std::cmp::Reverse(group.album.publish_time.unwrap_or(0)))
        }
        "byYear" => {
            let (from, to) = years.expect("按年列表已经验证年份范围");
            groups.retain(|group| {
                album_year(&group.album)
                    .is_some_and(|year| (from.min(to)..=from.max(to)).contains(&year))
            });
            let direction = if from > to { -1 } else { 1 };
            groups.sort_by_key(|group| album_year(&group.album).unwrap_or_default() * direction);
        }
        "recent" | "frequent" | "starred" | "byGenre" => {}
        _ => return Err(ApiError::invalid("不支持的专辑列表类型")),
    }
    let albums = page(&groups, offset, size)
        .iter()
        .map(|group| {
            ctx.album_object(
                &group.album,
                (!group.tracks.is_empty()).then_some(group.tracks.as_slice()),
            )
        })
        .collect::<Vec<_>>();
    Ok(Payload::new(
        if endpoint == "getAlbumList" {
            "albumList"
        } else {
            "albumList2"
        },
        json!({"album": albums}),
    ))
}

fn matches_genre(track: &Track, genre: &str) -> bool {
    genre == track.platform || genre == platform_name(&track.platform)
}

async fn song_list(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    let mut tracks = ctx.library().await?;
    let genre = ctx.params.get("genre");
    if endpoint == "getSongsByGenre" || !genre.is_empty() {
        tracks.retain(|track| matches_genre(track, genre));
    }
    if endpoint == "getRandomSongs" {
        tracks.shuffle(&mut rand::thread_rng());
    }
    let count = ctx.params.count(
        if endpoint == "getRandomSongs" {
            "size"
        } else {
            "count"
        },
        10,
    );
    let offset = if endpoint == "getRandomSongs" {
        0
    } else {
        ctx.params.offset("offset")
    };
    Ok(Payload::new(
        if endpoint == "getRandomSongs" {
            "randomSongs"
        } else {
            "songsByGenre"
        },
        json!({"song": ctx.songs(page(&tracks, offset, count), None)}),
    ))
}

fn child(id: &str, parent: &str, name: &str) -> Value {
    json!({"id": id, "parent": parent, "isDir": true, "title": name, "name": name})
}

async fn directory(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let id = match ctx.params.get("id") {
        "" | "dir-root" => "1",
        other => other,
    }
    .to_owned();
    let mut parent = "1".to_owned();
    let name;
    let children;
    if id == "1" {
        name = "在线音乐".into();
        let boards = ctx
            .host
            .catalog_boards(&CatalogBoardsRequest { platform: None })
            .await?
            .items;
        let mut platforms = HashSet::new();
        let mut output = vec![child("ad-root", "1", "歌手")];
        for board in boards {
            if platforms.insert(board.platform.clone()) {
                output.push(child(
                    &format!("dir-{}", board.platform),
                    "1",
                    &format!("{}榜单", platform_name(&board.platform)),
                ));
            }
        }
        children = output;
        parent.clear();
    } else if let Some(platform) = id.strip_prefix("dir-") {
        let boards = ctx
            .host
            .catalog_boards(&CatalogBoardsRequest {
                platform: Some(platform.into()),
            })
            .await?
            .items;
        if boards.is_empty() {
            return Err(ApiError::not_found());
        }
        name = format!("{}榜单", platform_name(platform));
        children = boards
            .iter()
            .map(|board| child(&board.id, &id, &board.name))
            .collect();
    } else if id.starts_with("lb-") {
        remote_id(&id, "lb-")?;
        let board = ctx
            .host
            .catalog_board(&CatalogBoardRequest { id: id.clone() })
            .await?;
        parent = format!("dir-{}", board.board.platform);
        name = board.board.name;
        children = ctx.songs(&board.items, None);
    } else if id == "ad-root" {
        name = "歌手".into();
        children = ["seen", "search", "starred"]
            .iter()
            .zip(["已见歌手", "搜索歌手", "收藏歌手"])
            .map(|(category, title)| child(&format!("ad-{category}"), &id, title))
            .collect();
    } else if matches!(id.as_str(), "ad-seen" | "ad-search" | "ad-starred") {
        parent = "ad-root".into();
        let mut artists = if id == "ad-starred" {
            ctx.stars()
                .await?
                .into_iter()
                .filter_map(|entry| match entry.item {
                    StarItem::Artist { artist } => Some(artist),
                    _ => None,
                })
                .collect()
        } else {
            let prefix = if id == "ad-search" {
                "search/v1/ar-"
            } else {
                "refs/v1/ar-"
            };
            stored_artists(ctx, prefix).await?
        };
        if id == "ad-seen" {
            artists.extend(group_artists(&ctx.library().await?));
        }
        artists.sort_by(|a, b| a.name.cmp(&b.name));
        let mut seen = HashSet::new();
        artists.retain(|artist| seen.insert(artist_id(artist)));
        name = match id.as_str() {
            "ad-search" => "搜索歌手",
            "ad-starred" => "收藏歌手",
            _ => "已见歌手",
        }
        .into();
        children = artists
            .iter()
            .map(|artist| {
                let artist_id = ctx.ids.artist(artist);
                child(
                    &artist_id,
                    &id,
                    &format!("{} · {}", platform_name(&artist.platform), artist.name),
                )
            })
            .collect();
    } else if id.starts_with("ar-") {
        let reference = ctx.ids.resolve_artist(&ctx.host, &id).await?;
        let detail = ctx
            .host
            .catalog_artist(&ArtistRequest { artist: reference })
            .await?;
        name = format!(
            "{} · {}",
            platform_name(&detail.artist.platform),
            detail.artist.name
        );
        parent = "ad-seen".into();
        children = vec![child(&artist_page(&id, 1), &id, "专辑第 1 页（每页 50）")];
    } else if id.starts_with("ap-") {
        let (artist_id, current) = parse_artist_page(&id)?;
        let reference = ctx.ids.resolve_artist(&ctx.host, &artist_id).await?;
        let response = ctx
            .host
            .catalog_artist_albums(&CatalogArtistAlbumsRequest {
                artist: reference,
                page: current,
            })
            .await?;
        name = format!("专辑第 {current} 页（每页 50）");
        parent = if current == 1 {
            artist_id.clone()
        } else {
            artist_page(&artist_id, current - 1)
        };
        let mut output = response
            .items
            .iter()
            .map(|album| {
                let mut object = ctx.album_object(album, None);
                object["parent"] = json!(id);
                object
            })
            .collect::<Vec<_>>();
        if response.has_more {
            output.push(child(
                &artist_page(&artist_id, current.saturating_add(1)),
                &id,
                &format!("专辑第 {} 页（每页 50）", current + 1),
            ));
        }
        children = output;
    } else if id.starts_with("al-") {
        let reference = ctx.ids.resolve_album(&ctx.host, &id).await?;
        let response = ctx
            .host
            .catalog_album(&AlbumRequest { album: reference })
            .await?;
        name = response.album.name.clone();
        parent = ctx.ids.artist(&album_artist(&response.album));
        children = ctx.songs(&response.items, Some(&id));
    } else if id.starts_with("pl-") {
        let playlist = ctx
            .host
            .playlists_get(&UserPlaylistRequest {
                user_id: ctx.user.id,
                id: id.clone(),
            })
            .await?
            .playlist;
        name = playlist.name;
        children = ctx.songs(
            &ctx.tracks(playlist.track_ids.unwrap_or_default()).await?,
            None,
        );
    } else {
        return Err(ApiError::not_found());
    }
    Ok(Payload::new(
        "directory",
        json!({"id": id, "parent": parent, "name": name, "child": children}),
    ))
}

async fn stored_artists(ctx: &RequestContext, prefix: &str) -> ApiResult<Vec<ArtistRef>> {
    let mut artists = Vec::new();
    let mut cursor = None;
    for _ in 0..100 {
        let result = ctx
            .host
            .storage_list(&StorageListRequest {
                prefix: prefix.into(),
                limit: 256,
                cursor,
            })
            .await?;
        for item in result.items {
            if let Ok(Reference::Artist { artist }) = serde_json::from_value(item.value) {
                artists.push(artist);
            }
        }
        cursor = result.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    Ok(artists)
}

async fn online_songlists(ctx: &mut RequestContext) -> ApiResult<Payload> {
    let platform = match ctx.params.get("source") {
        "" => "wy",
        other => other,
    }
    .to_owned();
    let page = ctx.params.positive("page", 1)?;
    let response = ctx
        .host
        .catalog_songlists(&CatalogSonglistsRequest {
            platform: platform.clone(),
            sort_id: ctx.params.optional("sort"),
            tag_id: ctx.params.optional("tag"),
            page,
        })
        .await?;
    let items = response.items.iter().map(|item| json!({"id": format!("sl-{platform}-{}", item.id), "name": item.name, "author": item.author, "comment": item.description, "playCount": item.play_count.unwrap_or(0)})).collect::<Vec<_>>();
    Ok(Payload::new(
        "songLists",
        json!({"songList": items, "page": page, "hasMore": response.has_more, "total": response.total.unwrap_or(items.len() as u64), "created": GENERATED_TIME}),
    ))
}
