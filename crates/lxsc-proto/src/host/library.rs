use serde::{Deserialize, Serialize};

use super::UserId;
use crate::{AlbumRef, ArtistRef, Items, TimestampMs, ValidationError, base64_decoded_len};

pub const PLAYLIST_TRACKS_MAX: usize = 2_000;
pub const PLAYLIST_COVER_MAX_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryContainsRequest {
    pub user_id: UserId,
    pub track_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySearchRequest {
    pub query: String,
    pub limit: u32,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    pub id: String,
    pub owner_id: UserId,
    pub owner_name: String,
    pub name: String,
    pub comment: Option<String>,
    pub public: bool,
    pub cover_id: Option<String>,
    pub track_count: u64,
    pub duration_ms: u64,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_ids: Option<Vec<String>>,
}

pub type PlaylistsListResponse = Items<Playlist>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistResponse {
    pub playlist: Playlist,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPlaylistRequest {
    pub user_id: UserId,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistsCreateRequest {
    pub user_id: UserId,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_id: Option<String>,
}

impl PlaylistsCreateRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_track_count(self.track_ids.as_deref().unwrap_or_default())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistsUpdateRequest {
    pub user_id: UserId,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistsTracksReplaceRequest {
    pub user_id: UserId,
    pub id: String,
    pub track_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

impl PlaylistsTracksReplaceRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_track_count(&self.track_ids)
    }
}

fn validate_track_count(track_ids: &[String]) -> Result<(), ValidationError> {
    if track_ids.len() > PLAYLIST_TRACKS_MAX {
        return Err(ValidationError::new("trackIds", "歌单最多容纳 2000 首曲目"));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistInsertAt {
    Start,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistsTracksAddRequest {
    pub user_id: UserId,
    pub id: String,
    pub track_ids: Vec<String>,
    pub at: PlaylistInsertAt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistsTracksAddResponse {
    pub added: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistsTracksRemoveRequest {
    pub user_id: UserId,
    pub id: String,
    pub track_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistsTracksRemoveResponse {
    pub removed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistsCoverPutRequest {
    pub user_id: UserId,
    pub content_type: String,
    #[serde(rename = "dataB64")]
    pub data_b64: String,
}

impl PlaylistsCoverPutRequest {
    /// 仅验证声明格式和解码长度，实际图像格式须由宿主检查。
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !self.content_type.eq_ignore_ascii_case("image/jpeg")
            && !self.content_type.eq_ignore_ascii_case("image/png")
        {
            return Err(ValidationError::new(
                "contentType",
                "歌单封面仅接受 JPEG 或 PNG",
            ));
        }
        let bytes = base64_decoded_len(&self.data_b64)
            .ok_or_else(|| ValidationError::new("dataB64", "封面不是标准 Base64"))?;
        if !(1..=PLAYLIST_COVER_MAX_BYTES).contains(&bytes) {
            return Err(ValidationError::new(
                "dataB64",
                "封面须非空且不得超过 5 MiB",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistsCoverPutResponse {
    pub cover_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StarKind {
    Track,
    Album,
    Artist,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum StarItem {
    Track { track_id: String },
    Album { album: AlbumRef },
    Artist { artist: ArtistRef },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarsSetRequest {
    pub user_id: UserId,
    pub starred: bool,
    pub items: Vec<StarItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarsListRequest {
    pub user_id: UserId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<StarKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarListItem {
    #[serde(flatten)]
    pub item: StarItem,
    pub created_at: TimestampMs,
}

pub type StarsListResponse = Items<StarListItem>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RatingsSetRequest {
    pub user_id: UserId,
    pub track_id: String,
    pub rating: u8,
}

impl RatingsSetRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.rating > 5 {
            return Err(ValidationError::new("rating", "评分为 1–5，0 表示清除"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RatingItem {
    pub track_id: String,
    pub rating: u8,
}

pub type RatingsListResponse = Items<RatingItem>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Queue {
    pub track_ids: Vec<String>,
    pub current_id: Option<String>,
    pub position_ms: u64,
    pub changed_at: TimestampMs,
    pub changed_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueGetResponse {
    pub queue: Option<Queue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuePutRequest {
    pub user_id: UserId,
    pub queue: Queue,
}
