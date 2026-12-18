//! 规范第 6 节：平台元数据请求与响应。

use serde::{Deserialize, Serialize};

use crate::validation::require_page;
use crate::{
    AlbumRef, ArtistRef, Empty, Items, Lyrics, Page, Track, TrackMediaRequest, ValidationError,
    validate_track_key,
};
pub use crate::{PicResponse, PlatformCapability, PlatformManifest, PlatformSpec};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    pub page: u32,
    pub limit: u32,
}

impl SearchRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        require_page(self.page)
    }
}

pub type SearchTracksRequest = SearchRequest;
pub type SearchTracksResponse = Page<Track>;
pub type SearchArtistsRequest = SearchRequest;
pub type SearchArtistsResponse = Page<ArtistRef>;
pub type SearchAlbumsRequest = SearchRequest;
pub type SearchAlbumsResponse = Page<AlbumRef>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackRequest {
    pub key: String,
}

impl TrackRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !validate_track_key(&self.key) {
            return Err(ValidationError::new("key", "平台曲目键格式无效"));
        }
        Ok(())
    }
}

pub type TrackResponse = Track;
pub type BoardsRequest = Empty;
pub type BoardsResponse = Items<BoardRef>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdPageRequest {
    pub id: String,
    pub page: u32,
}

impl IdPageRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        require_page(self.page)
    }
}

pub type BoardTracksRequest = IdPageRequest;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardTracksResponse {
    #[serde(flatten)]
    pub page: Page<Track>,
    pub page_size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SonglistsRequest {
    pub sort_id: Option<String>,
    pub tag_id: Option<String>,
    pub page: u32,
}

impl SonglistsRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        require_page(self.page)
    }
}

pub type SonglistsResponse = Page<SonglistSummary>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SonglistOption {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SonglistTagGroup {
    pub name: String,
    pub tags: Vec<SonglistOption>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SonglistTagsResponse {
    #[serde(default)]
    pub sorts: Vec<SonglistOption>,
    #[serde(default)]
    pub hot_tags: Vec<SonglistOption>,
    #[serde(default)]
    pub categories: Vec<SonglistTagGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SonglistSummary {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub play_count: Option<u64>,
}

pub type SonglistRequest = IdPageRequest;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SonglistInfo {
    pub name: String,
    pub cover: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SonglistResponse {
    #[serde(flatten)]
    pub page: Page<Track>,
    pub info: SonglistInfo,
    pub page_size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistRequest {
    pub artist: ArtistRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistResponse {
    pub artist: ArtistRef,
    pub description: Option<String>,
    pub track_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistAlbumsRequest {
    pub artist: ArtistRef,
    pub page: u32,
    pub limit: u32,
}

impl ArtistAlbumsRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        require_page(self.page)
    }
}

pub type ArtistAlbumsResponse = Page<AlbumRef>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumRequest {
    pub album: AlbumRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumResponse {
    pub album: AlbumRef,
    pub items: Vec<Track>,
}

pub type LyricRequest = TrackMediaRequest;
pub type LyricResponse = Lyrics;
pub type PicRequest = TrackMediaRequest;
