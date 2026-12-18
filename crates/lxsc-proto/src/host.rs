//! 规范第 8 节：宿主能力接口的请求与响应。

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::validation::is_hex;
pub use crate::{Empty, Items};
use crate::{PROTOCOL_VERSION, Quality, TimestampMs, ValidationError};

mod catalog;
mod library;
mod playback;
mod storage;

pub use catalog::*;
pub use library::*;
pub use playback::*;
pub use storage::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoResponse {
    pub version: String,
    pub protocol: u32,
    pub server_id: String,
    pub server_name: String,
}

impl InfoResponse {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.protocol != PROTOCOL_VERSION {
            return Err(ValidationError::new("protocol", "不支持的协议版本"));
        }
        if !is_hex(&self.server_id, 32) {
            return Err(ValidationError::new(
                "serverId",
                "服务器标识须为 32 位十六进制串",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsResponse {
    pub default_quality: Quality,
    pub search_limit: u32,
    pub public_playlists: bool,
    pub platforms: Vec<PlatformInfo>,
}

pub type UserId = i64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: UserId,
    pub name: String,
    pub is_admin: bool,
    pub quality: Quality,
    pub created_at: TimestampMs,
    pub credential_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserIdRequest {
    pub user_id: UserId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserResponse {
    pub user: User,
}

pub type UsersListResponse = Items<User>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "method",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum AuthVerifyRequest {
    Password {
        username: String,
        password: String,
    },
    SubsonicToken {
        username: String,
        token: String,
        salt: String,
    },
    Sha256 {
        username: String,
        digest: String,
    },
    ApiKey {
        api_key: String,
    },
}

impl AuthVerifyRequest {
    pub const fn method(&self) -> &'static str {
        match self {
            Self::Password { .. } => "password",
            Self::SubsonicToken { .. } => "subsonic-token",
            Self::Sha256 { .. } => "sha256",
            Self::ApiKey { .. } => "api-key",
        }
    }

    /// 仅校验凭据编码；凭据比对、限频以及错误码仍由宿主负责。
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::SubsonicToken { token, .. } if !is_hex(token, 32) => {
                Err(ValidationError::new("token", "凭据须为 32 位十六进制串"))
            }
            Self::Sha256 { digest, .. } if !is_hex(digest, 64) => {
                Err(ValidationError::new("digest", "凭据须为 64 位十六进制串"))
            }
            _ => Ok(()),
        }
    }
}

impl fmt::Debug for AuthVerifyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthVerifyRequest")
            .field("method", &self.method())
            .finish_non_exhaustive()
    }
}

/// 将全部宿主端点传给调用者的宏，每项为
/// `(方法名, GET|POST, path::host 下的常量名, host 下的请求类型名, host 下的响应类型名),`。
/// GET 的请求类型为 `Empty`，曲目搜索的 NDJSON 流另用 [`crate::host::SearchTracksLine`]。
#[macro_export]
macro_rules! for_each_host_endpoint {
    ($callback:ident) => {
        $callback! {
            (info, GET, INFO, Empty, InfoResponse),
            (settings, GET, SETTINGS, Empty, SettingsResponse),
            (auth_verify, POST, AUTH_VERIFY, AuthVerifyRequest, UserResponse),
            (users_get, POST, USERS_GET, UserIdRequest, UserResponse),
            (users_list, POST, USERS_LIST, Empty, UsersListResponse),
            (catalog_track, POST, CATALOG_TRACK, CatalogTrackRequest, CatalogTrackResponse),
            (catalog_tracks, POST, CATALOG_TRACKS, CatalogTracksRequest, TrackItemsResponse),
            (catalog_search_tracks, POST, CATALOG_SEARCH_TRACKS, CatalogSearchTracksRequest, CatalogSearchTracksResponse),
            (catalog_search_artists, POST, CATALOG_SEARCH_ARTISTS, CatalogSearchRequest, ArtistPageResponse),
            (catalog_search_albums, POST, CATALOG_SEARCH_ALBUMS, CatalogSearchRequest, AlbumPageResponse),
            (catalog_artist, POST, CATALOG_ARTIST, ArtistRequest, ArtistResponse),
            (catalog_artist_albums, POST, CATALOG_ARTIST_ALBUMS, CatalogArtistAlbumsRequest, AlbumPageResponse),
            (catalog_artist_tracks, POST, CATALOG_ARTIST_TRACKS, CatalogArtistTracksRequest, TrackItemsResponse),
            (catalog_album, POST, CATALOG_ALBUM, AlbumRequest, AlbumResponse),
            (catalog_boards, POST, CATALOG_BOARDS, CatalogBoardsRequest, CatalogBoardsResponse),
            (catalog_board, POST, CATALOG_BOARD, CatalogBoardRequest, CatalogBoardResponse),
            (catalog_songlists, POST, CATALOG_SONGLISTS, CatalogSonglistsRequest, SonglistsResponse),
            (catalog_songlist_tags, POST, CATALOG_SONGLIST_TAGS, CatalogSonglistTagsRequest, SonglistTagsResponse),
            (catalog_songlist, POST, CATALOG_SONGLIST, CatalogSonglistRequest, SonglistResponse),
            (catalog_lyric, POST, CATALOG_LYRIC, CatalogLyricRequest, Lyrics),
            (catalog_lyric_find, POST, CATALOG_LYRIC_FIND, CatalogLyricFindRequest, CatalogLyricFindResponse),
            (library_tracks, POST, LIBRARY_TRACKS, UserIdRequest, IdsResponse),
            (library_contains, POST, LIBRARY_CONTAINS, LibraryContainsRequest, IdsResponse),
            (library_search, POST, LIBRARY_SEARCH, LibrarySearchRequest, TrackItemsResponse),
            (playlists_list, POST, PLAYLISTS_LIST, UserIdRequest, PlaylistsListResponse),
            (playlists_get, POST, PLAYLISTS_GET, UserPlaylistRequest, PlaylistResponse),
            (playlists_create, POST, PLAYLISTS_CREATE, PlaylistsCreateRequest, PlaylistResponse),
            (playlists_update, POST, PLAYLISTS_UPDATE, PlaylistsUpdateRequest, PlaylistResponse),
            (playlists_tracks_replace, POST, PLAYLISTS_TRACKS_REPLACE, PlaylistsTracksReplaceRequest, PlaylistResponse),
            (playlists_tracks_add, POST, PLAYLISTS_TRACKS_ADD, PlaylistsTracksAddRequest, PlaylistsTracksAddResponse),
            (playlists_tracks_remove, POST, PLAYLISTS_TRACKS_REMOVE, PlaylistsTracksRemoveRequest, PlaylistsTracksRemoveResponse),
            (playlists_delete, POST, PLAYLISTS_DELETE, UserPlaylistRequest, Empty),
            (playlists_cover_put, POST, PLAYLISTS_COVER_PUT, PlaylistsCoverPutRequest, PlaylistsCoverPutResponse),
            (stars_set, POST, STARS_SET, StarsSetRequest, Empty),
            (stars_list, POST, STARS_LIST, StarsListRequest, StarsListResponse),
            (ratings_set, POST, RATINGS_SET, RatingsSetRequest, Empty),
            (ratings_list, POST, RATINGS_LIST, UserIdRequest, RatingsListResponse),
            (queue_get, POST, QUEUE_GET, UserIdRequest, QueueGetResponse),
            (queue_put, POST, QUEUE_PUT, QueuePutRequest, Empty),
            (playback_report, POST, PLAYBACK_REPORT, PlaybackReportRequest, Empty),
            (playback_now_playing, POST, PLAYBACK_NOW_PLAYING, Empty, NowPlayingResponse),
            (history_recent, POST, HISTORY_RECENT, HistoryRequest, IdsResponse),
            (history_frequent, POST, HISTORY_FREQUENT, HistoryRequest, IdsResponse),
            (playback_prepare, POST, PLAYBACK_PREPARE, PlaybackPrepareRequest, PlaybackPrepareResponse),
            (cover_prepare, POST, COVER_PREPARE, CoverPrepareRequest, CoverPrepareResponse),
            (storage_get, POST, STORAGE_GET, StorageGetRequest, StorageGetResponse),
            (storage_put, POST, STORAGE_PUT, StoragePutRequest, Empty),
            (storage_delete, POST, STORAGE_DELETE, StorageDeleteRequest, Empty),
            (storage_list, POST, STORAGE_LIST, StorageListRequest, StorageListResponse),
        }
    };
}
