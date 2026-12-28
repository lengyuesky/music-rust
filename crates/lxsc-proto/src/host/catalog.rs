use serde::{Deserialize, Serialize};

pub use crate::Lyrics;
pub use crate::platform::{
    AlbumRequest, AlbumResponse, ArtistRequest, ArtistResponse, SonglistResponse,
    SonglistTagsResponse, SonglistsResponse,
};
use crate::validation::require_page;
use crate::{
    AlbumRef, ArtistRef, Items, Page, PluginError, TimestampMs, Track, ValidationError,
    validate_platform_id,
};

pub type TrackItemsResponse = Items<Track>;
pub type ArtistPageResponse = Page<ArtistRef>;
pub type AlbumPageResponse = Page<AlbumRef>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdsResponse {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogTrackRequest {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogTrackResponse {
    pub track: Track,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogTracksRequest {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSearchRequest {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<String>>,
    pub page: u32,
    pub limit: u32,
}

impl CatalogSearchRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_search(self.page, self.platforms.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSearchTracksRequest {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<String>>,
    pub page: u32,
    pub limit: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
}

impl CatalogSearchTracksRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_search(self.page, self.platforms.as_deref())
    }
}

fn validate_search(page: u32, platforms: Option<&[String]>) -> Result<(), ValidationError> {
    require_page(page)?;
    for (index, platform) in platforms.unwrap_or_default().iter().enumerate() {
        if !validate_platform_id(platform) {
            return Err(ValidationError::new(
                format!("platforms[{index}]"),
                "平台标识格式无效",
            ));
        }
    }
    Ok(())
}

fn check_platform(platform: &str) -> Result<(), ValidationError> {
    if !validate_platform_id(platform) {
        return Err(ValidationError::new("platform", "平台标识格式无效"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSearchTracksResponse {
    pub items: Vec<Track>,
    pub failed: Vec<String>,
    /// 已成功平台是否还有下一页。旧宿主缺少此字段时，调用方仍需按原逻辑翻页。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_more: Option<bool>,
}

/// `stream: true` 时每个平台输出一行，不包裹在分页对象中。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchTracksLine {
    pub platform: String,
    pub items: Vec<Track>,
    pub error: Option<PluginError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogArtistAlbumsRequest {
    pub artist: ArtistRef,
    pub page: u32,
}

impl CatalogArtistAlbumsRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        require_page(self.page)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogArtistTracksRequest {
    pub artist: ArtistRef,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    pub id: String,
    pub platform: String,
    pub name: String,
    pub track_count: u64,
    pub duration_ms: u64,
    pub updated_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogBoardsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

impl CatalogBoardsRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.platform.as_deref().map_or(Ok(()), check_platform)
    }
}

pub type CatalogBoardsResponse = Items<Board>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogBoardRequest {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogBoardResponse {
    pub board: Board,
    pub items: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSonglistsRequest {
    pub platform: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_id: Option<String>,
    pub page: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSonglistTagsRequest {
    pub platform: String,
}

impl CatalogSonglistTagsRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_platform_id(&self.platform)
            .then_some(())
            .ok_or_else(|| ValidationError::new("platform", "平台标识格式无效"))
    }
}

impl CatalogSonglistsRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        check_platform(&self.platform)?;
        require_page(self.page)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSonglistRequest {
    pub platform: String,
    pub id: String,
    pub page: u32,
}

impl CatalogSonglistRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        check_platform(&self.platform)?;
        require_page(self.page)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogLyricRequest {
    pub track_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLyricFindRequest {
    pub artist: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLyricFindResponse {
    pub track: Track,
    pub lyrics: Lyrics,
}
