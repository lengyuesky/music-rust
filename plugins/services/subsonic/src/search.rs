use std::{collections::HashSet, future::Future};

use lxsc_plugin_sdk::{HostClient, HostError};
use lxsc_proto::{AlbumRef, ArtistRef, Page, Track, host::*};
use serde_json::json;

use crate::{
    RequestContext,
    ids::{album_id, artist_id},
    objects::{group_albums, group_artists},
    params::page,
    response::{ApiError, ApiResult, Payload},
};

/// 前缀仅用于选择宿主搜索平台，不由服务插件访问平台或公网。
fn parse_query(raw: &str) -> (String, Option<Vec<String>>, bool) {
    let raw = raw.trim();
    let mut query = raw.to_owned();
    let mut platforms = None;
    let mut local = false;
    if let Some((prefix, rest)) = raw.split_once([':', '：']) {
        let prefix = prefix.trim().to_ascii_lowercase();
        match prefix.as_str() {
            "local" => {
                local = true;
                query = rest.trim().into();
            }
            "online" | "net" => {
                query = rest.trim().into();
            }
            "wy" | "tx" | "kw" | "kg" | "mg" => {
                platforms = Some(vec![prefix]);
                query = rest.trim().into();
            }
            _ => {}
        }
    }
    if query == "\"\"" || query == "''" {
        query.clear();
    }
    (query, platforms, local)
}

pub(crate) async fn handle(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    let raw = match ctx.params.get("query") {
        "" => ctx.params.get("any"),
        query => query,
    };
    let (query, platforms, local) = parse_query(raw);
    let song_count = ctx.params.count(
        "songCount",
        if endpoint == "search" {
            ctx.params.count("count", 20)
        } else {
            20
        },
    );
    let song_offset = ctx
        .params
        .offset(if endpoint == "search" && !ctx.params.has("songOffset") {
            "offset"
        } else {
            "songOffset"
        });
    let artist_count = ctx.params.count("artistCount", 20);
    let artist_offset = ctx.params.offset("artistOffset");
    let album_count = ctx.params.count("albumCount", 20);
    let album_offset = ctx.params.offset("albumOffset");
    let (tracks, albums, artists) = if song_count + artist_count + album_count == 0 {
        (Vec::new(), Vec::new(), Vec::new())
    } else if query.is_empty() || local {
        let tracks = if query.is_empty() {
            ctx.library().await?
        } else {
            let mut tracks = Vec::new();
            // 保留原有两千首读取预算，但每次调用遵守宿主的一千首上限。
            for offset in [0, 1_000] {
                let items = ctx
                    .host
                    .library_search(&LibrarySearchRequest {
                        query: query.clone(),
                        limit: 1_000,
                        offset,
                    })
                    .await?
                    .items;
                let last = items.len() < 1_000;
                tracks.extend(items);
                if last {
                    break;
                }
            }
            tracks
        };
        let albums = group_albums(&tracks)
            .into_iter()
            .map(|group| group.album)
            .collect::<Vec<_>>();
        let mut albums = page(&albums, album_offset, album_count).to_vec();
        ctx.ids
            .restore_albums(&ctx.host, albums.iter_mut().collect())
            .await?;
        let artists = group_artists(&tracks);
        (
            page(&tracks, song_offset, song_count).to_vec(),
            albums,
            page(&artists, artist_offset, artist_count).to_vec(),
        )
    } else {
        let settings = ctx.settings().await?;
        let limit = settings.search_limit.clamp(1, 50);
        let request = CatalogSearchRequest {
            query: query.clone(),
            platforms: platforms.clone(),
            page: 1,
            limit,
        };
        let track_request = CatalogSearchTracksRequest {
            query,
            platforms,
            page: 1,
            limit,
            stream: Some(false),
        };
        let (tracks, albums, artists) = tokio::join!(
            track_window(&ctx.host, track_request, song_count, song_offset),
            album_window(&ctx.host, request.clone(), album_count, album_offset),
            artist_window(&ctx.host, request, artist_count, artist_offset),
        );
        let mut error = None;
        let tracks = partial(tracks, &mut error);
        let albums = partial(albums, &mut error);
        let artists = partial(artists, &mut error);
        if tracks.len() + albums.len() + artists.len() == 0
            && let Some(error) = error
        {
            return Err(error);
        }
        (tracks, albums, artists)
    };
    let songs = ctx.songs(&tracks, None);
    let albums = albums
        .iter()
        .map(|album| ctx.album_object(album, None))
        .collect::<Vec<_>>();
    let artists = artists
        .iter()
        .map(|artist| {
            let object = ctx.artist_object(artist);
            ctx.ids.mark_searched(&artist_id(artist));
            object
        })
        .collect::<Vec<_>>();
    let name = match endpoint {
        "search" => "searchResult",
        "search2" => "searchResult2",
        _ => "searchResult3",
    };
    let mut payload = json!({"song": songs, "album": albums, "artist": artists});
    if endpoint == "search" {
        payload["match"] = payload["song"].clone();
        payload["offset"] = json!(song_offset);
        payload["totalHits"] = json!(song_offset.saturating_add(tracks.len()));
    }
    Ok(Payload::new(name, payload))
}

fn partial<T>(result: ApiResult<Vec<T>>, error: &mut Option<ApiError>) -> Vec<T> {
    match result {
        Ok(items) => items,
        Err(failure) => {
            if error.is_none() {
                *error = Some(failure);
            }
            Vec::new()
        }
    }
}

/// 按实际返回数量消费页面，不使用“平台数 × 页长”猜测偏移；失败平台不会造成跳项。
async fn track_window(
    host: &HostClient,
    mut request: CatalogSearchTracksRequest,
    count: usize,
    offset: usize,
) -> ApiResult<Vec<Track>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    for current in 1..=100 {
        request.page = current;
        let response = match host.catalog_search_tracks(&request).await {
            Ok(response) => response,
            Err(error) if tracks.is_empty() => return Err(error.into()),
            Err(_) => return Ok(page(&tracks, offset, count).to_vec()),
        };
        let before = tracks.len();
        for track in response.items {
            if seen.insert(track.host_id()) {
                tracks.push(track);
            }
        }
        // 旧宿主没有分页标志；过滤或去重后的短页仍可能有后续曲目。
        if tracks.len() >= offset.saturating_add(count)
            || tracks.len() == before
            || response.has_more == Some(false)
        {
            return Ok(page(&tracks, offset, count).to_vec());
        }
    }
    if offset >= tracks.len() {
        Err(ApiError::new(0, "搜索偏移超过最多 100 页的读取预算"))
    } else {
        Ok(page(&tracks, offset, count).to_vec())
    }
}

async fn metadata_window<T: Clone, F, Fut, K>(
    count: usize,
    offset: usize,
    mut fetch: F,
    key: K,
) -> ApiResult<Vec<T>>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<Page<T>, HostError>>,
    K: Fn(&T) -> String,
{
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for current in 1..=100 {
        let response = match fetch(current).await {
            Ok(response) => response,
            Err(error) if items.is_empty() => return Err(error.into()),
            Err(_) => return Ok(page(&items, offset, count).to_vec()),
        };
        let before = items.len();
        for item in response.items {
            if seen.insert(key(&item)) {
                items.push(item);
            }
        }
        if items.len() >= offset.saturating_add(count)
            || items.len() == before
            || !response.has_more
        {
            return Ok(page(&items, offset, count).to_vec());
        }
    }
    if offset >= items.len() {
        Err(ApiError::new(0, "元数据搜索偏移超过最多 100 页的读取预算"))
    } else {
        Ok(page(&items, offset, count).to_vec())
    }
}

async fn artist_window(
    host: &HostClient,
    request: CatalogSearchRequest,
    count: usize,
    offset: usize,
) -> ApiResult<Vec<ArtistRef>> {
    metadata_window(
        count,
        offset,
        |page| {
            let host = host.clone();
            let request = CatalogSearchRequest {
                page,
                ..request.clone()
            };
            async move { host.catalog_search_artists(&request).await }
        },
        artist_id,
    )
    .await
}

async fn album_window(
    host: &HostClient,
    request: CatalogSearchRequest,
    count: usize,
    offset: usize,
) -> ApiResult<Vec<AlbumRef>> {
    metadata_window(
        count,
        offset,
        |page| {
            let host = host.clone();
            let request = CatalogSearchRequest {
                page,
                ..request.clone()
            };
            async move { host.catalog_search_albums(&request).await }
        },
        album_id,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::parse_query;

    #[test]
    fn 混合中英文冒号只解释最先出现的搜索前缀() {
        assert_eq!(
            parse_query(" WY ： 标题:副标题 "),
            ("标题:副标题".into(), Some(vec!["wy".into()]), false)
        );
        assert_eq!(
            parse_query("LOCAL：专辑:歌曲"),
            ("专辑:歌曲".into(), None, true)
        );
        assert_eq!(
            parse_query("net:标题：副标题"),
            ("标题：副标题".into(), None, false)
        );
        assert_eq!(
            parse_query("未知：wy:歌曲"),
            ("未知：wy:歌曲".into(), None, false)
        );
        assert_eq!(parse_query("online：\"\""), (String::new(), None, false));
    }
}
