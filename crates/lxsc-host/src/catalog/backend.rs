//! 平台插件的唯一调用适配器。截止时间由既有 PlatformClient 按协议 6.2 下发，结果在缓存前验证。

use std::time::Duration;

use async_trait::async_trait;
use lxsc_proto::{
    AlbumRef, ArtistRef, Empty, Lyrics, Page, PicResponse, PlatformCapability, PlatformSpec, Track,
    platform::*,
};
use serde_json::Value;

use crate::plugins::supervisor::Supervisor;

use super::{
    CatalogError, CatalogResult,
    ids::{track_id, valid_remote_id},
    lyrics::usable_lyrics,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Operation {
    SearchTracks,
    SearchArtists,
    SearchAlbums,
    Track,
    Boards,
    BoardTracks,
    Songlists,
    SonglistTags,
    Songlist,
    Artist,
    ArtistAlbums,
    Album,
    Lyric,
    Pic,
}

impl Operation {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::SearchTracks => "search/tracks",
            Self::SearchArtists => "search/artists",
            Self::SearchAlbums => "search/albums",
            Self::Track => "track",
            Self::Boards => "boards",
            Self::BoardTracks => "board/tracks",
            Self::Songlists => "songlists",
            Self::SonglistTags => "songlist-tags",
            Self::Songlist => "songlist",
            Self::Artist => "artist",
            Self::ArtistAlbums => "artist/albums",
            Self::Album => "album",
            Self::Lyric => "lyric",
            Self::Pic => "pic",
        }
    }

    pub(crate) fn capability(self) -> PlatformCapability {
        match self {
            Self::SearchTracks => PlatformCapability::SearchTracks,
            Self::SearchArtists => PlatformCapability::SearchArtists,
            Self::SearchAlbums => PlatformCapability::SearchAlbums,
            Self::Track => PlatformCapability::Track,
            Self::Boards | Self::BoardTracks => PlatformCapability::Boards,
            Self::Songlists | Self::Songlist => PlatformCapability::Songlists,
            Self::SonglistTags => PlatformCapability::SonglistTags,
            Self::Artist => PlatformCapability::Artist,
            Self::ArtistAlbums => PlatformCapability::ArtistAlbums,
            Self::Album => PlatformCapability::Album,
            Self::Lyric => PlatformCapability::Lyric,
            Self::Pic => PlatformCapability::Pic,
        }
    }

    pub(crate) fn deadline(self) -> Duration {
        Duration::from_secs(match self {
            Self::SearchTracks | Self::SearchArtists | Self::SearchAlbums => 15,
            Self::Lyric => 8,
            _ => 45,
        })
    }
}

#[async_trait]
pub(crate) trait Platforms: Send + Sync {
    fn ready(&self) -> Vec<PlatformSpec>;
    async fn call(
        &self,
        platform: &str,
        operation: Operation,
        input: Value,
    ) -> CatalogResult<Value>;
}

pub(crate) struct PluginPlatforms(pub(crate) Supervisor);

#[async_trait]
impl Platforms for PluginPlatforms {
    fn ready(&self) -> Vec<PlatformSpec> {
        self.0.ready_platforms()
    }

    async fn call(
        &self,
        platform: &str,
        operation: Operation,
        input: Value,
    ) -> CatalogResult<Value> {
        let client = self.0.platform(platform).map_err(|error| {
            tracing::debug!(%platform, %error, "没有可调用的平台插件");
            CatalogError::unavailable("平台插件暂未就绪")
        })?;
        macro_rules! call {
            ($method:ident) => {{
                let request = serde_json::from_value(input)
                    .map_err(|_| CatalogError::internal("宿主平台请求构造失败"))?;
                let value = client
                    .$method(&request)
                    .await
                    .map_err(CatalogError::platform)?;
                serde_json::to_value(value)
                    .map_err(|_| CatalogError::internal("平台响应序列化失败"))
            }};
        }
        match operation {
            Operation::SearchTracks => call!(search_tracks),
            Operation::SearchArtists => call!(search_artists),
            Operation::SearchAlbums => call!(search_albums),
            Operation::Track => call!(track),
            Operation::Boards => call!(boards),
            Operation::BoardTracks => call!(board_tracks),
            Operation::Songlists => call!(songlists),
            Operation::SonglistTags => call!(songlist_tags),
            Operation::Songlist => call!(songlist),
            Operation::Artist => call!(artist),
            Operation::ArtistAlbums => call!(artist_albums),
            Operation::Album => call!(album),
            Operation::Lyric => call!(lyric),
            Operation::Pic => call!(pic),
        }
    }
}

pub(crate) fn valid_artist(artist: &ArtistRef, platform: &str) -> bool {
    artist.platform == platform
        && !artist.name.trim().is_empty()
        && artist.name.len() <= 1024
        && artist.id.as_deref().is_none_or(valid_remote_id)
}

pub(crate) fn valid_album(album: &AlbumRef, platform: &str) -> bool {
    album.platform == platform
        && !album.name.trim().is_empty()
        && album.name.len() <= 1024
        && album.id.as_deref().is_none_or(valid_remote_id)
}

fn normalize_track(track: &mut Track, platform: &str) -> CatalogResult<()> {
    if track.platform != platform
        || track.validate_platform_result().is_err()
        || track.name.trim().is_empty()
        || track
            .artists
            .iter()
            .any(|artist| artist.name.trim().is_empty())
        || track.duration_ms > i64::MAX as u64
    {
        return Err(CatalogError::upstream("平台返回了无效曲目"));
    }
    track.id = Some(track_id(&track.platform, &track.key)?);
    Ok(())
}

pub(crate) fn normalize_response(
    platform: &str,
    operation: Operation,
    input: &Value,
    output: Value,
) -> CatalogResult<Value> {
    let invalid = || CatalogError::upstream("平台返回了不符合协议的元数据");
    macro_rules! typed {
        ($type:ty) => {
            serde_json::from_value::<$type>(output).map_err(|_| invalid())?
        };
    }
    match operation {
        Operation::SearchTracks => {
            let mut result = typed!(Page<Track>);
            for track in &mut result.items {
                normalize_track(track, platform)?;
            }
            result
                .items
                .truncate(input["limit"].as_u64().unwrap_or(100) as usize);
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::Track => {
            let mut track = typed!(Track);
            normalize_track(&mut track, platform)?;
            if input["key"].as_str() != Some(track.key.as_str()) {
                return Err(CatalogError::upstream("平台按键返回了另一首曲目"));
            }
            serde_json::to_value(track).map_err(|_| invalid())
        }
        Operation::SearchArtists | Operation::ArtistAlbums | Operation::SearchAlbums => {
            if operation == Operation::SearchArtists {
                let mut result = typed!(Page<ArtistRef>);
                if result
                    .items
                    .iter()
                    .any(|artist| !valid_artist(artist, platform))
                {
                    return Err(invalid());
                }
                result
                    .items
                    .truncate(input["limit"].as_u64().unwrap_or(50) as usize);
                serde_json::to_value(result).map_err(|_| invalid())
            } else {
                let mut result = typed!(Page<AlbumRef>);
                if result
                    .items
                    .iter()
                    .any(|album| !valid_album(album, platform))
                {
                    return Err(invalid());
                }
                result
                    .items
                    .truncate(input["limit"].as_u64().unwrap_or(50) as usize);
                serde_json::to_value(result).map_err(|_| invalid())
            }
        }
        Operation::Boards => {
            let result = typed!(BoardsResponse);
            if result
                .items
                .iter()
                .any(|board| !valid_remote_id(&board.id) || board.name.trim().is_empty())
            {
                return Err(invalid());
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::BoardTracks => {
            let mut result = typed!(BoardTracksResponse);
            if result.page_size > 100_000
                || result.page.total.is_some_and(|total| total > 1_000_000)
                || result.page.items.len() > 100_000
            {
                return Err(invalid());
            }
            for track in &mut result.page.items {
                normalize_track(track, platform)?;
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::SonglistTags => {
            let result = typed!(SonglistTagsResponse);
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::Songlists => {
            let result = typed!(SonglistsResponse);
            if result
                .items
                .iter()
                .any(|list| !valid_remote_id(&list.id) || list.name.trim().is_empty())
            {
                return Err(invalid());
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::Songlist => {
            let mut result = typed!(SonglistResponse);
            for track in &mut result.page.items {
                normalize_track(track, platform)?;
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::Artist => {
            let result = typed!(ArtistResponse);
            if !valid_artist(&result.artist, platform) {
                return Err(invalid());
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::Album => {
            let mut result = typed!(AlbumResponse);
            if !valid_album(&result.album, platform) {
                return Err(invalid());
            }
            if result.items.is_empty() {
                return Err(CatalogError::unavailable("专辑暂未返回曲目"));
            }
            for track in &mut result.items {
                normalize_track(track, platform)?;
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::Lyric => {
            let result = typed!(Lyrics);
            if !usable_lyrics(&result) {
                return Err(CatalogError::upstream("平台没有返回歌词正文"));
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
        Operation::Pic => {
            let result = typed!(PicResponse);
            if super::cover::valid_cover_url(&result.url).is_none() {
                return Err(CatalogError::upstream("平台返回了无效封面地址"));
            }
            serde_json::to_value(result).map_err(|_| invalid())
        }
    }
}

// 使用 Empty 的显式类型，防止调用端把空对象误写成 null。
pub(crate) fn empty_input() -> Empty {
    Empty {}
}
