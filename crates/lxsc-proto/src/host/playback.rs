use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de};

use super::UserId;
use crate::{AlbumRef, ArtistRef, Items, Quality, TimestampMs, Track};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackEvent {
    Started,
    Played,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackReportRequest {
    pub user_id: UserId,
    pub track_id: String,
    pub event: PlaybackEvent,
    pub client: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlayingItem {
    pub user_name: String,
    pub track_id: String,
    pub client: String,
    pub updated_at: TimestampMs,
}

pub type NowPlayingResponse = Items<NowPlayingItem>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRequest {
    pub user_id: UserId,
    pub limit: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryPreference {
    Auto,
    Proxy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackPurpose {
    Stream,
    Download,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackClient {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackPrepareRequest {
    pub user_id: UserId,
    pub track_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<Quality>,
    pub delivery: DeliveryPreference,
    pub purpose: PlaybackPurpose,
    pub record: bool,
    pub client: PlaybackClient,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub if_range: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaDelivery {
    Redirect,
    Proxy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackMedia {
    pub delivery: MediaDelivery,
    pub quality: Quality,
    pub content_type: String,
    pub length: Option<u64>,
    /// 上游 ETag 响应头原文。
    pub etag: Option<String>,
    /// 上游 Last-Modified 响应头原文。
    pub last_modified: Option<String>,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackPrepareResponse {
    pub ticket: String,
    pub track: Track,
    pub media: PlaybackMedia,
}

/// 8.7 的封面目标，六选一。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum CoverTarget {
    Track { track_id: String },
    Album { album: AlbumRef },
    Artist { artist: ArtistRef },
    Playlist { playlist_id: String },
    Cover { cover_id: String },
    Board { board_id: String },
}

impl<'de> Deserialize<'de> for CoverTarget {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // 普通 untagged 枚举会忽略第二个已知键；使用映射访问保留重复键检测。
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "camelCase")]
        enum TargetField {
            TrackId,
            Album,
            Artist,
            PlaylistId,
            CoverId,
            BoardId,
            #[serde(other)]
            Unknown,
        }

        struct TargetVisitor;

        impl<'de> de::Visitor<'de> for TargetVisitor {
            type Value = CoverTarget;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("恰好包含一个已知目标字段的 JSON 对象")
            }

            fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut target = None;
                while let Some(field) = map.next_key()? {
                    let next = match field {
                        TargetField::TrackId => CoverTarget::Track {
                            track_id: map.next_value()?,
                        },
                        TargetField::Album => CoverTarget::Album {
                            album: map.next_value()?,
                        },
                        TargetField::Artist => CoverTarget::Artist {
                            artist: map.next_value()?,
                        },
                        TargetField::PlaylistId => CoverTarget::Playlist {
                            playlist_id: map.next_value()?,
                        },
                        TargetField::CoverId => CoverTarget::Cover {
                            cover_id: map.next_value()?,
                        },
                        TargetField::BoardId => CoverTarget::Board {
                            board_id: map.next_value()?,
                        },
                        TargetField::Unknown => {
                            map.next_value::<de::IgnoredAny>()?;
                            continue;
                        }
                    };
                    if target.replace(next).is_some() {
                        return Err(de::Error::custom("target 只能包含一个已知目标字段"));
                    }
                }
                target.ok_or_else(|| de::Error::custom("target 缺少已知目标字段"))
            }
        }

        deserializer.deserialize_map(TargetVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverPrepareRequest {
    pub user_id: UserId,
    pub target: CoverTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverPrepareResponse {
    pub ticket: String,
}
