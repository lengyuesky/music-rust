//! 歌手、专辑与歌单广场。未声明的可选能力只在宿主内回落，不向插件探测未知接口。

use std::{collections::HashSet, time::Duration};

use lxsc_proto::{
    AlbumRef, ArtistRef, Empty, Page, PlatformCapability, Track,
    host::{CatalogSonglistRequest, CatalogSonglistTagsRequest, CatalogSonglistsRequest},
    platform::*,
};

use super::{
    Catalog, CatalogError, CatalogResult,
    backend::{Operation, valid_album, valid_artist},
    ids::valid_remote_id,
    search::{albums_from_tracks, artists_from_tracks},
};

const DIRECTORY_TTL: Duration = Duration::from_secs(1800);
const DIRECTORY_BUDGET: Duration = Duration::from_secs(45);

// 必须记住这一页所有条目；用 any 会提前停止，把重复页误认成新页。
fn record_new(tracks: &[Track], seen: &mut HashSet<String>) -> bool {
    let before = seen.len();
    seen.extend(tracks.iter().map(Track::host_id));
    seen.len() != before
}

pub(super) fn artist_matches(track: &Track, artist: &ArtistRef) -> bool {
    track.platform == artist.platform
        && track.artists.iter().any(|candidate| {
            artist
                .id
                .as_ref()
                .is_some_and(|id| candidate.id.as_ref() == Some(id))
                || candidate
                    .name
                    .trim()
                    .eq_ignore_ascii_case(artist.name.trim())
                || candidate.name.trim().to_lowercase() == artist.name.trim().to_lowercase()
        })
}

pub(super) fn album_matches(track: &Track, album: &AlbumRef) -> bool {
    if track.platform != album.platform {
        return false;
    }
    let Some(candidate) = &track.album else {
        return false;
    };
    if let Some(id) = &album.id {
        return candidate.id.as_ref() == Some(id);
    }
    candidate.name.trim().to_lowercase() == album.name.trim().to_lowercase()
        && (album.artist.is_empty()
            || track.artists.iter().any(|artist| {
                artist.name.trim().to_lowercase() == album.artist.trim().to_lowercase()
            }))
}

impl Catalog {
    pub(crate) async fn songlist_tags(
        &self,
        request: CatalogSonglistTagsRequest,
    ) -> CatalogResult<SonglistTagsResponse> {
        request
            .validate()
            .map_err(|_| CatalogError::bad_request("歌单标签平台标识无效"))?;
        if !self.supports(&request.platform, PlatformCapability::SonglistTags) {
            return Ok(SonglistTagsResponse::default());
        }
        let _permit = self.0.foreground.acquire().await?;
        match self
            .call(
                &request.platform,
                Operation::SonglistTags,
                &Empty {},
                DIRECTORY_TTL,
            )
            .await
        {
            Ok(response) => Ok(response),
            Err(error) if error.protocol().code == lxsc_proto::ErrorCode::Unsupported => {
                Ok(SonglistTagsResponse::default())
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn artist(&self, artist: ArtistRef) -> CatalogResult<ArtistResponse> {
        if !valid_artist(&artist, &artist.platform)
            || !lxsc_proto::validate_platform_id(&artist.platform)
        {
            return Err(CatalogError::bad_request("歌手引用无效"));
        }
        let _permit = self.0.foreground.acquire().await?;
        self.artist_inner(artist).await
    }

    pub(super) async fn artist_inner(
        &self,
        mut artist: ArtistRef,
    ) -> CatalogResult<ArtistResponse> {
        if self.supports(&artist.platform, PlatformCapability::Artist) {
            return self
                .call(
                    &artist.platform,
                    Operation::Artist,
                    &ArtistRequest {
                        artist: artist.clone(),
                    },
                    DIRECTORY_TTL,
                )
                .await;
        }
        // 只有名称定位的平台保留原引用；歌曲搜索用于补 ID/头像，不提前扫描专辑。
        let page = self
            .search_track_page(
                &artist.platform,
                &SearchRequest {
                    query: artist.name.clone(),
                    page: 1,
                    limit: 50,
                },
                Duration::from_secs(self.settings().await?.search_cache_ttl),
            )
            .await?;
        if let Some(resolved) = artists_from_tracks(&page, &artist.name)
            .items
            .into_iter()
            .find(|candidate| {
                candidate.name.trim().to_lowercase() == artist.name.trim().to_lowercase()
            })
        {
            if artist.id.is_none() {
                artist.id = resolved.id;
            }
            if artist.avatar.is_none() {
                artist.avatar = resolved.avatar;
            }
            if artist.album_count.is_none() {
                artist.album_count = resolved.album_count;
            }
        }
        Ok(ArtistResponse {
            artist,
            description: None,
            track_count: page.total,
        })
    }

    pub(crate) async fn artist_albums(
        &self,
        artist: ArtistRef,
        page: u32,
    ) -> CatalogResult<Page<AlbumRef>> {
        if page == 0
            || page > 1000
            || !valid_artist(&artist, &artist.platform)
            || !lxsc_proto::validate_platform_id(&artist.platform)
        {
            return Err(CatalogError::bad_request("歌手引用或页码无效"));
        }
        let _permit = self.0.foreground.acquire().await?;
        if self.supports(&artist.platform, PlatformCapability::ArtistAlbums) {
            return self
                .call(
                    &artist.platform,
                    Operation::ArtistAlbums,
                    &ArtistAlbumsRequest {
                        artist: artist.clone(),
                        page,
                        limit: 50,
                    },
                    DIRECTORY_TTL,
                )
                .await;
        }
        tokio::time::timeout(DIRECTORY_BUDGET, self.artist_albums_fallback(artist, page))
            .await
            .map_err(|_| CatalogError::timeout())?
    }

    async fn artist_albums_fallback(
        &self,
        artist: ArtistRef,
        page: u32,
    ) -> CatalogResult<Page<AlbumRef>> {
        let ttl = Duration::from_secs(self.settings().await?.search_cache_ttl);
        let start = (page as usize - 1) * 50;
        let end = start + 50;
        let mut albums = Vec::new();
        let mut seen = HashSet::new();
        let mut seen_tracks = HashSet::new();
        let mut more = true;
        for remote_page in 1..=1000 {
            let tracks = self
                .search_track_page(
                    &artist.platform,
                    &SearchRequest {
                        query: artist.name.clone(),
                        page: remote_page,
                        limit: 50,
                    },
                    ttl,
                )
                .await?;
            let fresh = record_new(&tracks.items, &mut seen_tracks);
            if remote_page > 1 && !fresh && tracks.has_more {
                return Err(CatalogError::upstream("歌手曲目搜索重复分页"));
            }
            let filtered = Page {
                items: tracks
                    .items
                    .into_iter()
                    .filter(|track| artist_matches(track, &artist))
                    .collect(),
                total: tracks.total,
                has_more: tracks.has_more,
            };
            for album in albums_from_tracks(&filtered, "").items {
                let key = album
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("{}|{}", album.name, album.artist));
                if seen.insert(key) {
                    albums.push(album);
                }
            }
            more = tracks.has_more;
            if albums.len() > end || !more {
                break;
            }
            if remote_page == 1000 {
                return Err(CatalogError::new(
                    lxsc_proto::ErrorCode::LimitExceeded,
                    "歌手目录分页过多",
                ));
            }
        }
        let total = (!more).then_some(albums.len() as u64);
        let has_more = more || albums.len() > end;
        let items = albums.into_iter().skip(start).take(50).collect();
        Ok(Page {
            items,
            total,
            has_more,
        })
    }

    pub(crate) async fn artist_tracks(
        &self,
        artist: ArtistRef,
        limit: u32,
    ) -> CatalogResult<Vec<Track>> {
        if limit == 0
            || limit > 1000
            || !valid_artist(&artist, &artist.platform)
            || !lxsc_proto::validate_platform_id(&artist.platform)
        {
            return Err(CatalogError::bad_request("歌手引用或曲目数量无效"));
        }
        let _permit = self.0.foreground.acquire().await?;
        tokio::time::timeout(DIRECTORY_BUDGET, async {
            let mut items = self.local_artist_tracks(&artist).await?;
            let mut seen = items.iter().map(Track::host_id).collect::<HashSet<_>>();
            let ttl = Duration::from_secs(self.settings().await?.search_cache_ttl);
            for page in 1..=1000 {
                if items.len() >= limit as usize {
                    break;
                }
                let result = self
                    .search_track_page(
                        &artist.platform,
                        &SearchRequest {
                            query: artist.name.clone(),
                            page,
                            limit: 100,
                        },
                        ttl,
                    )
                    .await?;
                let mut fresh = false;
                for track in result.items {
                    if seen.insert(track.host_id()) {
                        fresh = true;
                        if artist_matches(&track, &artist) {
                            items.push(track);
                        }
                    }
                }
                if !result.has_more {
                    break;
                }
                if !fresh && page > 1 {
                    return Err(CatalogError::upstream("歌手曲目搜索重复分页"));
                }
                if page == 1000 {
                    return Err(CatalogError::new(
                        lxsc_proto::ErrorCode::LimitExceeded,
                        "歌手曲目分页过多",
                    ));
                }
            }
            items.truncate(limit as usize);
            self.remember(&items).await?;
            Ok(items)
        })
        .await
        .map_err(|_| CatalogError::timeout())?
    }

    pub(super) async fn local_artist_tracks(
        &self,
        artist: &ArtistRef,
    ) -> CatalogResult<Vec<Track>> {
        let tracks = self
            .0
            .db
            .catalog_reference_tracks(
                &artist.platform,
                true,
                artist.id.as_deref(),
                &artist.name,
                self.0.clock.now_ms(),
            )
            .await
            .map_err(CatalogError::database)?;
        Ok(tracks
            .into_iter()
            .filter(|track| artist_matches(track, artist))
            .collect())
    }

    pub(super) async fn local_album_tracks(&self, album: &AlbumRef) -> CatalogResult<Vec<Track>> {
        let tracks = self
            .0
            .db
            .catalog_reference_tracks(
                &album.platform,
                false,
                album.id.as_deref(),
                &album.name,
                self.0.clock.now_ms(),
            )
            .await
            .map_err(CatalogError::database)?;
        Ok(tracks
            .into_iter()
            .filter(|track| album_matches(track, album))
            .collect())
    }

    pub(crate) async fn album(&self, album: AlbumRef) -> CatalogResult<AlbumResponse> {
        if !valid_album(&album, &album.platform)
            || !lxsc_proto::validate_platform_id(&album.platform)
        {
            return Err(CatalogError::bad_request("专辑引用无效"));
        }
        let _permit = self.0.foreground.acquire().await?;
        let result: AlbumResponse = if self.supports(&album.platform, PlatformCapability::Album) {
            self.call(
                &album.platform,
                Operation::Album,
                &AlbumRequest {
                    album: album.clone(),
                },
                DIRECTORY_TTL,
            )
            .await?
        } else {
            tokio::time::timeout(DIRECTORY_BUDGET, self.album_fallback(album))
                .await
                .map_err(|_| CatalogError::timeout())??
        };
        if result.items.is_empty() {
            return Err(CatalogError::unavailable("专辑暂未返回曲目"));
        }
        self.remember(&result.items).await?;
        Ok(result)
    }

    async fn album_fallback(&self, mut album: AlbumRef) -> CatalogResult<AlbumResponse> {
        let mut items = self.local_album_tracks(&album).await?;
        let mut seen = items.iter().map(Track::host_id).collect::<HashSet<_>>();
        let mut remote_seen = HashSet::new();
        let ttl = Duration::from_secs(self.settings().await?.search_cache_ttl);
        for page in 1..=1000 {
            let result = self
                .search_track_page(
                    &album.platform,
                    &SearchRequest {
                        query: format!("{} {}", album.name, album.artist).trim().to_owned(),
                        page,
                        limit: 100,
                    },
                    ttl,
                )
                .await?;
            let fresh = record_new(&result.items, &mut remote_seen);
            for track in result.items {
                if album_matches(&track, &album) && seen.insert(track.host_id()) {
                    items.push(track);
                }
            }
            if !result.has_more {
                break;
            }
            if !fresh && page > 1 {
                return Err(CatalogError::upstream("专辑搜索重复分页"));
            }
            if page == 1000 {
                return Err(CatalogError::new(
                    lxsc_proto::ErrorCode::LimitExceeded,
                    "专辑回落分页过多",
                ));
            }
        }
        album.track_count = Some(items.len() as u64);
        if album.cover.is_none() {
            album.cover = items.first().and_then(|track| track.cover.clone());
        }
        Ok(AlbumResponse { album, items })
    }

    pub(crate) async fn songlists(
        &self,
        request: CatalogSonglistsRequest,
    ) -> CatalogResult<SonglistsResponse> {
        request
            .validate()
            .map_err(|_| CatalogError::bad_request("歌单广场平台或页码无效"))?;
        let invalid_filter = |id: &String| id.len() > 512 || id.chars().any(char::is_control);
        if request.sort_id.as_ref().is_some_and(invalid_filter)
            || request.tag_id.as_ref().is_some_and(invalid_filter)
        {
            return Err(CatalogError::bad_request("歌单广场排序或标签无效"));
        }
        let _permit = self.0.foreground.acquire().await?;
        self.call(
            &request.platform,
            Operation::Songlists,
            &SonglistsRequest {
                sort_id: request.sort_id,
                tag_id: request.tag_id,
                page: request.page,
            },
            DIRECTORY_TTL,
        )
        .await
    }

    pub(crate) async fn songlist(
        &self,
        request: CatalogSonglistRequest,
    ) -> CatalogResult<SonglistResponse> {
        request
            .validate()
            .map_err(|_| CatalogError::bad_request("在线歌单平台或页码无效"))?;
        if !valid_remote_id(&request.id) {
            return Err(CatalogError::bad_request("在线歌单标识无效"));
        }
        let _permit = self.0.foreground.acquire().await?;
        let result: SonglistResponse = self
            .call(
                &request.platform,
                Operation::Songlist,
                &IdPageRequest {
                    id: request.id,
                    page: request.page,
                },
                DIRECTORY_TTL,
            )
            .await?;
        self.remember(&result.page.items).await?;
        Ok(result)
    }
}
